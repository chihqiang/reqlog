use std::collections::HashSet;
use std::fmt::Write as _;

use serde_json::Value;
use url::Url;

use crate::config::limits::{
    MAX_JSON_TREE_DEPTH, MAX_JSON_TREE_NODES, MAX_MARKUP_PRETTY_BYTES, MAX_MULTIPART_PARTS,
    MAX_STRUCTURED_FIELDS,
};
use crate::record::{Body, BodyError, Header, Record};

use super::body_view as body;

/// 检测到的捕获正文类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BodyKind {
    /// JSON。
    Json,
    /// XML。
    Xml,
    /// HTML。
    Html,
    /// `application/x-www-form-urlencoded`。
    Form,
    /// Multipart 内容。
    Multipart,
    /// 解码后的文本。
    Text,
    /// 不透明或二进制内容。
    Binary,
}

impl BodyKind {
    /// 详情标题中使用的简短标签。
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::Html => "HTML",
            Self::Form => "form",
            Self::Multipart => "multipart",
            Self::Text => "text",
            Self::Binary => "binary",
        }
    }
}

/// 同一正文在展示与结构化两种形式下的呈现。
pub(crate) struct BodyView {
    /// 根据媒体类型或内容检测到的内容类别。
    pub kind: BodyKind,
    /// Request/Response 面板使用的文本（JSON/标记语言会进行美化）。
    pub display: String,
    /// Structured 面板使用的非 JSON 结构化文本（空正文、解析错误、表单、multipart 等）。
    structured: Option<String>,
    /// JSON 解析成功时的树根值，供结构化面板直接构建可折叠树。
    json: Option<Value>,
    /// 展示文本是否为二进制预览。
    pub binary: bool,
    /// 解码说明。
    pub notes: Vec<String>,
}

/// 解码正文并准备其展示与结构化表示。
#[cfg(test)]
pub(crate) fn analyze_body(body: &Body, headers: &[Header]) -> Result<BodyView, BodyError> {
    analyze_body_inner(body, headers, true, true)
}

/// 只准备 Request/Response 面板需要的展示文本，跳过表单与 multipart 结构化解析。
pub(crate) fn analyze_body_display(body: &Body, headers: &[Header]) -> Result<BodyView, BodyError> {
    analyze_body_inner(body, headers, false, true)
}

/// 只准备 Structured 面板需要的解析结果；JSON 正文无需额外序列化美化文本。
fn analyze_body_structured(body: &Body, headers: &[Header]) -> Result<BodyView, BodyError> {
    analyze_body_inner(body, headers, true, false)
}

fn analyze_body_inner(
    body: &Body,
    headers: &[Header],
    structured_requested: bool,
    pretty_json: bool,
) -> Result<BodyView, BodyError> {
    let rendered = body::render(body, headers)?;
    let binary = rendered.binary;
    let mut notes = rendered.notes;
    let mut display = rendered.content;
    let content_type = content_type(headers);
    let media_type = media_type(content_type);
    if display.is_empty() && !binary {
        return Ok(BodyView {
            kind: BodyKind::Text,
            display,
            structured: structured_requested.then(|| "(empty)".to_owned()),
            json: None,
            binary,
            notes,
        });
    }
    let mut parsed_json = None;
    let kind = match classify_by_media_type(&media_type, binary) {
        Some(BodyKind::Json) => {
            parsed_json = Some(serde_json::from_str::<Value>(display.trim()));
            BodyKind::Json
        }
        Some(kind) => kind,
        None => {
            let trimmed = display.trim_start();
            if trimmed.starts_with('{') || trimmed.starts_with('[') {
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(value) => {
                        parsed_json = Some(Ok(value));
                        BodyKind::Json
                    }
                    Err(_) => sniff_text_body_kind(trimmed),
                }
            } else {
                sniff_text_body_kind(trimmed)
            }
        }
    };
    let mut structured = None;
    let mut json = None;

    match kind {
        BodyKind::Json => {
            let parsed =
                parsed_json.unwrap_or_else(|| serde_json::from_str::<Value>(display.trim()));
            match parsed {
                Ok(value) => {
                    if pretty_json {
                        display = serde_json::to_string_pretty(&value).unwrap_or(display);
                    }
                    if structured_requested {
                        json = Some(value);
                    }
                }
                Err(error) => {
                    if structured_requested {
                        structured = Some(format!("JSON could not be parsed: {error}"));
                    }
                }
            }
        }
        BodyKind::Xml | BodyKind::Html => {
            if display.len() <= MAX_MARKUP_PRETTY_BYTES {
                display = pretty_markup(&display, kind == BodyKind::Html);
            } else {
                notes.push(format!(
                    "Markup is larger than {MAX_MARKUP_PRETTY_BYTES} bytes; pretty-printing was skipped."
                ));
            }
        }
        BodyKind::Form => {
            if structured_requested {
                structured = Some(form_fields(&display));
            }
        }
        BodyKind::Multipart => {
            if structured_requested {
                structured = if let Some(content_type) = content_type
                    && let Some(boundary) = content_type_parameter(content_type, "boundary")
                {
                    let payload = body::decode_payload(body, headers)?;
                    Some(multipart_parts(&payload.bytes, &boundary))
                } else {
                    Some("Multipart body: boundary parameter is missing.".to_owned())
                };
            }
        }
        BodyKind::Text | BodyKind::Binary => {}
    }

    Ok(BodyView {
        kind,
        display,
        structured,
        json,
        binary,
        notes,
    })
}

/// 结构化面板中一个可见 JSON 树节点的导航信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StructuredNode {
    /// 稳定的节点路径，用于折叠状态与选中状态。
    pub(crate) path: String,
    /// 父节点在可见节点列表中的下标；根节点为 `None`。
    pub(crate) parent: Option<usize>,
    /// 是否包含可折叠的子节点。
    pub(crate) collapsible: bool,
    /// 当前是否处于展开状态。
    pub(crate) expanded: bool,
    /// 节点在渲染文本中的逻辑行号（从 0 开始）。
    pub(crate) line: usize,
}

/// 结构化面板的渲染结果。
#[derive(Debug, Clone)]
pub(crate) struct StructuredRender {
    /// 完整结构化文本。
    pub(crate) text: String,
    /// 按显示顺序排列的可见 JSON 树节点。
    pub(crate) nodes: Vec<StructuredNode>,
}

enum DocumentLine {
    Text(String),
    Node(usize),
}

struct DocumentNode {
    path: String,
    parent: Option<usize>,
    depth: usize,
    label: String,
    collapsible: bool,
}

/// 可折叠的 Structured 面板文档，解析一次后可反复按折叠/选中状态渲染。
pub(crate) struct StructuredDocument {
    lines: Vec<DocumentLine>,
    nodes: Vec<DocumentNode>,
}

impl StructuredDocument {
    /// 从记录构建结构化文档，解析请求与响应正文中的 JSON 树。
    pub(crate) fn build(record: &Record) -> Result<Self, BodyError> {
        let mut builder = DocumentBuilder::default();
        builder.push_text("Request");
        if let Some(section) = query_parameters(&record.client_request_url) {
            builder.push_multiline(&section);
        }
        if let Some(section) = request_cookies(&record.request.headers) {
            builder.push_multiline(&section);
        }
        builder.push_structured_body(
            "Request body",
            record.request.body.as_ref(),
            &record.request.headers,
            "request",
        )?;
        builder.push_text("");
        builder.push_text("Response");
        match &record.response {
            Some(response) => {
                builder.push_text(&format!("Status: {}", response.status_code));
                if let Some(section) = response_cookies(&response.headers) {
                    builder.push_multiline(&section);
                }
                builder.push_structured_body(
                    "Response body",
                    response.body.as_ref(),
                    &response.headers,
                    "response",
                )?;
            }
            None => builder.push_text("  not received"),
        }
        Ok(Self {
            lines: builder.lines,
            nodes: builder.nodes,
        })
    }

    /// 按折叠集合与选中路径渲染文本，并返回可见节点列表与行号。
    pub(crate) fn render(
        &self,
        collapsed: &HashSet<String>,
        selected: Option<&str>,
    ) -> StructuredRender {
        let mut hidden = vec![false; self.nodes.len()];
        for (index, node) in self.nodes.iter().enumerate() {
            hidden[index] = node.parent.is_some_and(|parent| {
                hidden[parent]
                    || (self.nodes[parent].collapsible
                        && collapsed.contains(&self.nodes[parent].path))
            });
        }
        let mut text = String::new();
        let mut visible_nodes = Vec::new();
        let mut visible_index = vec![None; self.nodes.len()];
        let mut line_number = 0usize;
        for line in &self.lines {
            match line {
                DocumentLine::Text(value) => {
                    text.push_str(value);
                    text.push('\n');
                    line_number += 1;
                }
                DocumentLine::Node(node_index) => {
                    if hidden[*node_index] {
                        continue;
                    }
                    let node = &self.nodes[*node_index];
                    let expanded = !collapsed.contains(&node.path);
                    let marker = if node.collapsible {
                        if expanded { "▾ " } else { "▸ " }
                    } else if node.depth == 0 {
                        ""
                    } else {
                        "  "
                    };
                    let selected_here = selected == Some(node.path.as_str());
                    if selected_here {
                        text.push_str("> ");
                    }
                    text.extend(std::iter::repeat_n(' ', node.depth * 2));
                    text.push_str(marker);
                    text.push_str(&node.label);
                    text.push('\n');
                    let visible_position = visible_nodes.len();
                    visible_index[*node_index] = Some(visible_position);
                    visible_nodes.push(StructuredNode {
                        path: node.path.clone(),
                        parent: node.parent.and_then(|parent| visible_index[parent]),
                        collapsible: node.collapsible,
                        expanded,
                        line: line_number,
                    });
                    line_number += 1;
                }
            }
        }
        StructuredRender {
            text,
            nodes: visible_nodes,
        }
    }
}

#[derive(Default)]
struct DocumentBuilder {
    lines: Vec<DocumentLine>,
    nodes: Vec<DocumentNode>,
}

impl DocumentBuilder {
    fn push_text(&mut self, text: &str) {
        self.lines.push(DocumentLine::Text(text.to_owned()));
    }

    fn push_multiline(&mut self, text: &str) {
        for line in text.lines() {
            self.push_text(line);
        }
    }

    fn add_node(
        &mut self,
        path: String,
        parent: Option<usize>,
        depth: usize,
        label: String,
        collapsible: bool,
    ) -> usize {
        let index = self.nodes.len();
        self.nodes.push(DocumentNode {
            path,
            parent,
            depth,
            label,
            collapsible,
        });
        self.lines.push(DocumentLine::Node(index));
        index
    }

    fn push_structured_body(
        &mut self,
        label: &str,
        body: Option<&Body>,
        headers: &[Header],
        root_path: &str,
    ) -> Result<(), BodyError> {
        let Some(body) = body else {
            self.push_text(&format!("{label}: none"));
            return Ok(());
        };
        let view = analyze_body_structured(body, headers)?;
        self.push_text(&format!(
            "{label}: {} ({})",
            view.kind.label(),
            body_description(body)
        ));
        if let Some(value) = &view.json {
            self.push_json_tree(root_path, value);
        } else if let Some(structured) = view.structured {
            self.push_multiline(&structured);
        } else if matches!(view.kind, BodyKind::Xml | BodyKind::Html | BodyKind::Text)
            && !view.display.is_empty()
        {
            self.push_multiline(&view.display);
        } else if view.binary {
            self.push_text("  Binary body; see the Request/Response pane.");
        }
        for note in view.notes {
            self.push_text(&format!("Note: {note}"));
        }
        Ok(())
    }

    fn push_json_tree(&mut self, root_path: &str, value: &Value) {
        let mut remaining = MAX_JSON_TREE_NODES;
        let mut truncated = false;
        let (label, collapsible) = match value {
            Value::Object(map) => (format!("JSON tree (object, {} keys)", map.len()), true),
            Value::Array(items) => (format!("JSON tree (array, {} items)", items.len()), true),
            other => (format!("JSON tree: {}", json_value(other)), false),
        };
        let root = self.add_node(root_path.to_owned(), None, 0, label, collapsible);
        match value {
            Value::Object(map) => {
                let mut children = map.iter().map(|(key, value)| (json_key(key), value));
                self.push_json_children(
                    root,
                    root_path,
                    &mut children,
                    1,
                    &mut remaining,
                    &mut truncated,
                );
            }
            Value::Array(items) => {
                let mut children = items
                    .iter()
                    .enumerate()
                    .map(|(index, value)| (format!("[{index}]"), value));
                self.push_json_children(
                    root,
                    root_path,
                    &mut children,
                    1,
                    &mut remaining,
                    &mut truncated,
                );
            }
            _ => {}
        }
        if truncated {
            self.push_text("… tree truncated");
        }
    }

    fn push_json_children(
        &mut self,
        parent: usize,
        parent_path: &str,
        children: &mut dyn Iterator<Item = (String, &Value)>,
        depth: usize,
        remaining: &mut usize,
        truncated: &mut bool,
    ) {
        for (ordinal, (label, value)) in children.enumerate() {
            if *remaining == 0 {
                *truncated = true;
                break;
            }
            *remaining -= 1;
            let path = format!("{parent_path}/{ordinal}");
            let (text, collapsible) = match value {
                Value::Object(map) => (format!("{label}: object ({} keys)", map.len()), true),
                Value::Array(items) => (format!("{label}: array ({} items)", items.len()), true),
                other => (format!("{label}: {}", json_value(other)), false),
            };
            let node = self.add_node(path.clone(), Some(parent), depth, text, collapsible);
            match value {
                Value::Object(map) => {
                    if depth >= MAX_JSON_TREE_DEPTH {
                        *truncated = true;
                    } else {
                        let mut children = map.iter().map(|(key, value)| (json_key(key), value));
                        self.push_json_children(
                            node,
                            &path,
                            &mut children,
                            depth + 1,
                            remaining,
                            truncated,
                        );
                    }
                }
                Value::Array(items) => {
                    if depth >= MAX_JSON_TREE_DEPTH {
                        *truncated = true;
                    } else {
                        let mut children = items
                            .iter()
                            .enumerate()
                            .map(|(index, value)| (format!("[{index}]"), value));
                        self.push_json_children(
                            node,
                            &path,
                            &mut children,
                            depth + 1,
                            remaining,
                            truncated,
                        );
                    }
                }
                _ => {}
            }
        }
    }
}

/// 为记录渲染结构化详情面板。
pub(crate) fn structured_text(record: &Record) -> Result<String, BodyError> {
    let document = StructuredDocument::build(record)?;
    Ok(document.render(&HashSet::new(), None).text)
}

fn body_description(body: &Body) -> String {
    let mut description = format!("{} bytes captured", body.captured_bytes);
    match body.total_bytes {
        Some(total) => description.push_str(&format!(", {total} bytes total")),
        None => description.push_str(", total unknown"),
    }
    if body.truncated {
        description.push_str(", truncated");
    }
    description
}

fn content_type(headers: &[Header]) -> Option<&str> {
    headers
        .iter()
        .rev()
        .find(|header| header.name.eq_ignore_ascii_case("content-type"))
        .map(|header| header.value.as_str())
}

fn media_type(content_type: Option<&str>) -> String {
    content_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn content_type_parameter(content_type: &str, name: &str) -> Option<String> {
    content_type.split(';').skip(1).find_map(|parameter| {
        let (key, value) = parameter.split_once('=')?;
        if key.trim().eq_ignore_ascii_case(name) {
            Some(value.trim().trim_matches('"').to_owned())
        } else {
            None
        }
    })
}

/// 根据显式 Content-Type 和二进制标志确定正文类别；无法确定时返回 `None` 进行内容嗅探。
fn classify_by_media_type(media_type: &str, binary: bool) -> Option<BodyKind> {
    if media_type == "application/json"
        || media_type == "text/json"
        || media_type.ends_with("+json")
    {
        return Some(BodyKind::Json);
    }
    if media_type == "text/html" || media_type == "application/xhtml+xml" {
        return Some(BodyKind::Html);
    }
    if media_type == "application/xml" || media_type == "text/xml" || media_type.ends_with("+xml") {
        return Some(BodyKind::Xml);
    }
    if media_type == "application/x-www-form-urlencoded" {
        return Some(BodyKind::Form);
    }
    if media_type.starts_with("multipart/") {
        return Some(BodyKind::Multipart);
    }
    if binary {
        return Some(BodyKind::Binary);
    }
    None
}

/// 对没有显式媒体类型的文本内容进行轻量嗅探，区分 HTML、XML 与普通文本。
fn sniff_text_body_kind(content: &str) -> BodyKind {
    if !content.starts_with('<') {
        return BodyKind::Text;
    }
    if content
        .get(..14)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("<!doctype html"))
        || super::text_search::contains_ascii_case_insensitive(content, "<html")
    {
        BodyKind::Html
    } else {
        BodyKind::Xml
    }
}

/// 解析请求 URL 的查询参数，生成受 `MAX_STRUCTURED_FIELDS` 限制的字段列表。
fn query_parameters(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let pairs = url
        .query_pairs()
        .take(MAX_STRUCTURED_FIELDS + 1)
        .collect::<Vec<_>>();
    if pairs.is_empty() {
        return None;
    }
    let truncated = pairs.len() > MAX_STRUCTURED_FIELDS;
    let mut output = format!(
        "Query parameters ({})\n",
        pairs.len().min(MAX_STRUCTURED_FIELDS)
    );
    for (name, value) in pairs.iter().take(MAX_STRUCTURED_FIELDS) {
        writeln!(output, "  {} = {}", clean_value(name), clean_value(value)).ok();
    }
    if truncated {
        writeln!(output, "  … more parameters omitted").ok();
    }
    Some(output)
}

/// 解析请求头中的 Cookie 并生成受字段上限限制的键值列表。
fn request_cookies(headers: &[Header]) -> Option<String> {
    let mut cookies = Vec::new();
    for header in headers {
        if !header.name.eq_ignore_ascii_case("cookie") {
            continue;
        }
        for part in header.value.split(';') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            cookies.push((name.trim().to_owned(), value.trim().to_owned()));
        }
    }
    if cookies.is_empty() {
        return None;
    }
    let mut output = format!("Request cookies ({})\n", cookies.len());
    for (name, value) in cookies.iter().take(MAX_STRUCTURED_FIELDS) {
        writeln!(output, "  {} = {}", clean_value(name), clean_value(value)).ok();
    }
    if cookies.len() > MAX_STRUCTURED_FIELDS {
        writeln!(output, "  … more cookies omitted").ok();
    }
    Some(output)
}

/// 解析 `Set-Cookie` 响应头，输出 Cookie 键值及其属性，并限制条目数量。
fn response_cookies(headers: &[Header]) -> Option<String> {
    let cookies = headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case("set-cookie"))
        .collect::<Vec<_>>();
    if cookies.is_empty() {
        return None;
    }
    let mut output = format!("Response cookies ({})\n", cookies.len());
    for header in cookies.iter().take(MAX_STRUCTURED_FIELDS) {
        let mut parts = header.value.split(';');
        let pair = parts.next().unwrap_or("").trim();
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        writeln!(
            output,
            "  {} = {}",
            clean_value(name.trim()),
            clean_value(value.trim())
        )
        .ok();
        for attribute in parts {
            let attribute = attribute.trim();
            if attribute.is_empty() {
                continue;
            }
            if let Some((key, value)) = attribute.split_once('=') {
                writeln!(
                    output,
                    "    {} = {}",
                    clean_value(key.trim()),
                    clean_value(value.trim())
                )
                .ok();
            } else {
                writeln!(output, "    {}", clean_value(attribute)).ok();
            }
        }
    }
    if cookies.len() > MAX_STRUCTURED_FIELDS {
        writeln!(output, "  … more cookies omitted").ok();
    }
    Some(output)
}

fn clean_value(value: &str) -> String {
    value
        .replace('\r', "\\r")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

fn form_fields(content: &str) -> String {
    let pairs = url::form_urlencoded::parse(content.as_bytes())
        .take(MAX_STRUCTURED_FIELDS + 1)
        .collect::<Vec<_>>();
    let total = pairs.len().min(MAX_STRUCTURED_FIELDS);
    let mut output = format!("Form fields ({total})\n");
    for (name, value) in pairs.iter().take(MAX_STRUCTURED_FIELDS) {
        writeln!(output, "  {} = {}", clean_value(name), clean_value(value)).ok();
    }
    if pairs.len() > MAX_STRUCTURED_FIELDS {
        writeln!(output, "  … more fields omitted").ok();
    }
    output
}

fn json_key(key: &str) -> String {
    serde_json::to_string(key).unwrap_or_else(|_| format!("{key:?}"))
}

fn json_value(value: &Value) -> String {
    match value {
        Value::String(text) => {
            let text = serde_json::to_string(text).unwrap_or_else(|_| format!("{text:?}"));
            if text.chars().count() > 240 {
                format!("{}…", text.chars().take(239).collect::<String>())
            } else {
                text
            }
        }
        other => other.to_string(),
    }
}

/// 按标签层级重新缩进 XML/HTML 文本，处理注释、CDATA、void 元素以及 script/style 的原始内容。
fn pretty_markup(input: &str, html: bool) -> String {
    const VOID_HTML_TAGS: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
        "source", "track", "wbr",
    ];
    let mut output = String::new();
    let mut depth = 0usize;
    let mut index = 0usize;
    let mut raw_tag: Option<String> = None;

    while index < input.len() {
        if let Some(tag) = raw_tag.as_deref() {
            if let Some(relative) = find_closing_tag(&input[index..], tag) {
                write_indented_text(&mut output, depth, &input[index..index + relative]);
                index += relative;
                raw_tag = None;
                continue;
            }
            write_indented_text(&mut output, depth, &input[index..]);
            break;
        }
        if input.as_bytes()[index] == b'<' {
            if input[index..].starts_with("<!--")
                && let Some(end) = input[index + 4..].find("-->")
            {
                let token = &input[index..index + 4 + end + 3];
                push_indented(&mut output, depth, token);
                index += 4 + end + 3;
                continue;
            }
            if input[index..].starts_with("<![CDATA[")
                && let Some(end) = input[index + 9..].find("]]>")
            {
                let token = &input[index..index + 9 + end + 3];
                push_indented(&mut output, depth, token);
                index += 9 + end + 3;
                continue;
            }
            if let Some(end) = find_tag_end(input, index) {
                let token = &input[index..=end];
                if token.starts_with("</") {
                    depth = depth.saturating_sub(1);
                    push_indented(&mut output, depth, token);
                } else if token.starts_with("<?") || token.starts_with("<!") {
                    push_indented(&mut output, depth, token);
                } else {
                    push_indented(&mut output, depth, token);
                    let name = tag_name(token).to_ascii_lowercase();
                    let self_closing = token.trim_end().ends_with("/>");
                    let void = html && VOID_HTML_TAGS.contains(&name.as_str());
                    if !self_closing && !void {
                        depth += 1;
                        if html && (name == "script" || name == "style") {
                            raw_tag = Some(name);
                        }
                    }
                }
                index = end + 1;
                continue;
            }
        }
        let next = input[index..]
            .find('<')
            .map_or(input.len(), |offset| index + offset);
        write_indented_text(&mut output, depth, &input[index..next]);
        index = next;
    }
    output.trim_end().to_owned()
}

/// 在输入中不区分大小写地查找 `</tag` 的起始位置，用于定位 script/style 的结束标签。
fn find_closing_tag(input: &str, tag: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    let tag = tag.as_bytes();
    let needle_len = tag.len() + 2;
    let mut index = 0;
    while index + needle_len <= bytes.len() {
        if bytes[index] == b'<'
            && bytes[index + 1] == b'/'
            && bytes[index + 2..index + 2 + tag.len()].eq_ignore_ascii_case(tag)
        {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// 查找标签结束的 `>` 位置，忽略引号内的字符。
fn find_tag_end(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut quote: Option<u8> = None;
    let mut index = start + 1;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(quote_byte) = quote {
            if byte == quote_byte {
                quote = None;
            }
        } else {
            match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'>' => return Some(index),
                _ => {}
            }
        }
        index += 1;
    }
    None
}

fn tag_name(token: &str) -> &str {
    token
        .trim_start_matches('<')
        .trim_start_matches('/')
        .trim_start_matches('?')
        .trim_start_matches('!')
        .split(|character: char| character.is_whitespace() || character == '/' || character == '>')
        .next()
        .unwrap_or("")
}

fn write_indented_text(output: &mut String, depth: usize, text: &str) {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if !text.is_empty() {
        push_indented(output, depth, &text);
    }
}

fn push_indented(output: &mut String, depth: usize, line: &str) {
    output.push_str(&"  ".repeat(depth));
    output.push_str(line);
    output.push('\n');
}

/// 按 boundary 切分 multipart 正文，解析各部分的名称、文件名、类型、大小和文本预览。
fn multipart_parts(bytes: &[u8], boundary: &str) -> String {
    let delimiter = format!("--{boundary}").into_bytes();
    let Some(mut position) = find_subslice(bytes, &delimiter, 0) else {
        return format!("Multipart parts: boundary `{boundary}` was not found.\n");
    };
    let mut parts = Vec::new();
    let mut truncated = false;
    loop {
        position += delimiter.len();
        if bytes.get(position..position + 2) == Some(b"--") {
            break;
        }
        if bytes.get(position..position + 2) == Some(b"\r\n") {
            position += 2;
        } else if bytes.get(position) == Some(&b'\n') {
            position += 1;
        } else if position >= bytes.len() {
            break;
        }
        let Some(next) = find_subslice(bytes, &delimiter, position) else {
            break;
        };
        let mut part = &bytes[position..next];
        if part.ends_with(b"\r\n") {
            part = &part[..part.len().saturating_sub(2)];
        } else if part.ends_with(b"\n") {
            part = &part[..part.len().saturating_sub(1)];
        }
        parts.push(parse_multipart_part(part));
        if parts.len() >= MAX_MULTIPART_PARTS {
            truncated = true;
            break;
        }
        position = next;
    }

    let mut output = format!("Multipart parts ({})\n", parts.len());
    for (index, part) in parts.iter().enumerate() {
        write!(output, "  [{index}]").ok();
        match &part.name {
            Some(name) => write!(output, " name={}", clean_value(name)).ok(),
            None => write!(output, " name=(none)").ok(),
        };
        if let Some(filename) = &part.filename {
            write!(output, " filename={}", clean_value(filename)).ok();
        }
        if let Some(content_type) = &part.content_type {
            write!(output, " type={}", clean_value(content_type)).ok();
        }
        writeln!(output, " size={} bytes", part.data.len()).ok();
        if let Some(preview) = part.preview() {
            writeln!(output, "    preview: {}", clean_value(&preview)).ok();
        }
    }
    if truncated {
        writeln!(output, "  … more parts omitted").ok();
    }
    output
}

struct MultipartPart<'a> {
    name: Option<String>,
    filename: Option<String>,
    content_type: Option<String>,
    data: &'a [u8],
}

impl MultipartPart<'_> {
    /// 为文本类型的部分生成最多 240 个字符的预览；二进制内容或含 NUL 字节时返回 `None`。
    fn preview(&self) -> Option<String> {
        let is_text = self.content_type.as_deref().is_none_or(|content_type| {
            let media_type = content_type
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            media_type.starts_with("text/")
                || media_type == "application/json"
                || media_type.ends_with("+json")
                || media_type.contains("xml")
        });
        if !is_text || self.data.contains(&0) {
            return None;
        }
        let text = String::from_utf8_lossy(self.data);
        let mut preview = text.chars().take(240).collect::<String>();
        if text.chars().count() > 240 {
            preview.push('…');
        }
        Some(preview)
    }
}

/// 解析单个 multipart 部分的头部，提取 `name`、`filename` 和 `Content-Type`。
fn parse_multipart_part(part: &[u8]) -> MultipartPart<'_> {
    let (header, data) = split_part_headers(part);
    let header = String::from_utf8_lossy(header);
    let mut name = None;
    let mut filename = None;
    let mut content_type = None;
    for line in header.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("content-disposition") {
            name = disposition_parameter(value, "name");
            filename = disposition_parameter(value, "filename");
        } else if key.trim().eq_ignore_ascii_case("content-type") {
            content_type = Some(value.trim().to_owned());
        }
    }
    MultipartPart {
        name,
        filename,
        content_type,
        data,
    }
}

fn split_part_headers(part: &[u8]) -> (&[u8], &[u8]) {
    if let Some(index) = find_subslice(part, b"\r\n\r\n", 0) {
        (&part[..index], &part[index + 4..])
    } else if let Some(index) = find_subslice(part, b"\n\n", 0) {
        (&part[..index], &part[index + 2..])
    } else {
        (&[], part)
    }
}

fn disposition_parameter(value: &str, name: &str) -> Option<String> {
    for parameter in value.split(';').skip(1) {
        let Some((key, value)) = parameter.trim().split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case(name) {
            return Some(value.trim().trim_matches('"').replace("\\\"", "\""));
        }
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    if needle.is_empty() || start > haystack.len() {
        return None;
    }
    haystack[start..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| start + offset)
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    use super::*;
    use crate::record::{
        ConnectionType, Direction, RecordState, RequestData, ResponseData, Timing,
    };

    fn body(data: &[u8], content_type: &str) -> (Body, Vec<Header>) {
        (
            Body {
                data_base64: base64::engine::general_purpose::STANDARD.encode(data),
                captured_bytes: data.len() as u64,
                total_bytes: Some(data.len() as u64),
                truncated: false,
            },
            vec![Header {
                name: "Content-Type".to_owned(),
                value: content_type.to_owned(),
            }],
        )
    }

    #[test]
    fn json_gets_pretty_display_and_parsed_value() {
        let (body, headers) = body(br#"{"a":1,"items":[true,{"x":"y"}]}"#, "application/json");
        let view = analyze_body(&body, &headers).unwrap();

        assert_eq!(view.kind, BodyKind::Json);
        assert!(view.display.contains("\n  \"a\": 1"));
        assert!(view.json.is_some());
        assert!(view.structured.is_none());
    }

    #[test]
    fn display_only_analysis_skips_structured_payloads() {
        let (json_body, headers) = body(br#"{"a":1}"#, "application/json");
        let view = analyze_body_display(&json_body, &headers).unwrap();
        assert!(view.json.is_none());
        assert!(view.display.contains("\n  \"a\": 1"));

        let (form_body, headers) = body(b"name=Alice", "application/x-www-form-urlencoded");
        let view = analyze_body_display(&form_body, &headers).unwrap();
        assert!(view.structured.is_none());
    }

    #[test]
    fn structured_document_renders_foldable_json_tree() {
        let (body, headers) = body(br#"{"a":1,"items":[true,{"x":"y"}]}"#, "application/json");
        let record = Record {
            id: "r".to_owned(),
            started_at: "2026-01-01T00:00:00Z".to_owned(),
            http_version: "HTTP/1.1".to_owned(),
            client_addr: "127.0.0.1:1".to_owned(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Http,
            client_request_url: "http://example.com/".to_owned(),
            upstream_url: None,
            host_rewrite: None,
            state: RecordState::Completed,
            timing: Timing {
                request_sent_ms: None,
                response_headers_ms: None,
                completed_ms: None,
            },
            connection: None,
            request: RequestData {
                method: "POST".to_owned(),
                headers,
                body: Some(body),
            },
            response: None,
            error: None,
            websocket: None,
        };
        let document = StructuredDocument::build(&record).unwrap();
        let rendered = document.render(&HashSet::new(), Some("request/1"));
        assert!(rendered.text.contains("▾ JSON tree (object, 2 keys)"));
        assert!(rendered.text.contains(">   ▾ \"items\": array (2 items)"));
        assert!(rendered.text.contains("[0]: true"));
        assert_eq!(rendered.nodes.len(), 6);
        assert_eq!(rendered.nodes[2].path, "request/1");
        assert_eq!(rendered.nodes[2].parent, Some(0));
        assert!(rendered.nodes[2].collapsible);
        assert!(rendered.nodes[2].expanded);

        let collapsed = HashSet::from(["request/1".to_owned()]);
        let folded = document.render(&collapsed, Some("request/1"));
        assert!(folded.text.contains(">   ▸ \"items\": array (2 items)"));
        assert!(!folded.text.contains("[0]: true"));
        assert_eq!(folded.nodes.len(), 3);
        assert!(!folded.nodes[2].expanded);
    }

    #[test]
    fn json_tree_truncates_large_documents() {
        let mut object = serde_json::Map::new();
        for index in 0..(MAX_JSON_TREE_NODES + 50) {
            object.insert(format!("key-{index}"), Value::from(index));
        }
        let data = serde_json::to_vec(&Value::Object(object)).unwrap();
        let (body, headers) = body(&data, "application/json");
        let view = analyze_body_structured(&body, &headers).unwrap();
        let mut builder = DocumentBuilder::default();
        builder.push_json_tree("request", view.json.as_ref().unwrap());

        assert_eq!(builder.nodes.len(), MAX_JSON_TREE_NODES + 1);
        assert!(
            builder
                .lines
                .iter()
                .any(|line| matches!(line, DocumentLine::Text(text) if text == "… tree truncated"))
        );
    }

    #[test]
    fn json_and_markup_are_sniffed_without_explicit_media_type() {
        let (json_body, headers) = body(br#" {"a":1} "#, "text/plain");
        let view = analyze_body(&json_body, &headers).unwrap();
        assert_eq!(view.kind, BodyKind::Json);
        assert!(view.json.is_some());
        assert!(view.display.contains("\"a\": 1"));

        let (html_body, headers) =
            body(b"<!DOCTYPE HTML><HTML><body>hi</body></html>", "text/plain");
        let view = analyze_body(&html_body, &headers).unwrap();
        assert_eq!(view.kind, BodyKind::Html);

        let (text_body, headers) = body(b"{not json", "text/plain");
        let view = analyze_body(&text_body, &headers).unwrap();
        assert_eq!(view.kind, BodyKind::Text);
    }

    #[test]
    fn xml_and_html_are_pretty_printed() {
        let (xml_body, headers) =
            body(b"<root><child>hi</child><empty/></root>", "application/xml");
        let view = analyze_body(&xml_body, &headers).unwrap();
        assert_eq!(view.kind, BodyKind::Xml);
        assert!(view.display.contains("  <child>"));
        assert!(view.display.contains("    hi"));

        let (html_body, headers) = body(
            b"<!doctype html><html><body><p>Hello <b>world</b></p><br></body></html>",
            "text/html",
        );
        let view = analyze_body(&html_body, &headers).unwrap();
        assert_eq!(view.kind, BodyKind::Html);
        assert!(view.display.contains("  <body>"));
        assert!(view.display.contains("    <p>"));
    }

    #[test]
    fn form_fields_are_decoded() {
        let (body, headers) = body(
            b"name=Alice+Smith&tag=a&tag=b%20c",
            "application/x-www-form-urlencoded",
        );
        let view = analyze_body(&body, &headers).unwrap();
        let structured = view.structured.unwrap();
        assert!(structured.contains("  name = Alice Smith"));
        assert!(structured.contains("  tag = a"));
        assert!(structured.contains("  tag = b c"));
    }

    #[test]
    fn multipart_parts_are_listed() {
        let data = b"--abc\r\nContent-Disposition: form-data; name=\"field\"\r\n\r\nvalue\r\n--abc\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nhello\r\n--abc--\r\n";
        let (body, headers) = body(data, "multipart/form-data; boundary=abc");
        let view = analyze_body(&body, &headers).unwrap();
        let structured = view.structured.unwrap();
        assert!(structured.contains("name=field"));
        assert!(structured.contains("filename=a.txt"));
        assert!(structured.contains("preview: hello"));
    }

    #[test]
    fn query_cookies_and_response_cookies_are_structured() {
        let record = Record {
            id: "r".to_owned(),
            started_at: "2026-01-01T00:00:00Z".to_owned(),
            http_version: "HTTP/1.1".to_owned(),
            client_addr: "127.0.0.1:1".to_owned(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Http,
            client_request_url: "http://example.com/?q=hello+world&q=again".to_owned(),
            upstream_url: None,
            host_rewrite: None,
            state: RecordState::Completed,
            timing: Timing {
                request_sent_ms: None,
                response_headers_ms: None,
                completed_ms: None,
            },
            connection: None,
            request: RequestData {
                method: "GET".to_owned(),
                headers: vec![Header {
                    name: "Cookie".to_owned(),
                    value: "session=abc; theme=dark".to_owned(),
                }],
                body: None,
            },
            response: Some(ResponseData {
                status_code: 200,
                headers: vec![Header {
                    name: "Set-Cookie".to_owned(),
                    value: "session=abc; Path=/; HttpOnly; SameSite=Lax".to_owned(),
                }],
                body: None,
            }),
            error: None,
            websocket: None,
        };

        let text = structured_text(&record).unwrap();
        assert!(text.contains("Query parameters (2)"));
        assert!(text.contains("  q = hello world"));
        assert!(text.contains("Request cookies (2)"));
        assert!(text.contains("  session = abc"));
        assert!(text.contains("Response cookies (1)"));
        assert!(text.contains("    Path = /"));
        assert!(text.contains("    HttpOnly"));
    }

    #[test]
    fn malformed_json_reports_a_parse_error() {
        let (body, headers) = body(b"{not json", "application/json");
        let view = analyze_body(&body, &headers).unwrap();
        assert_eq!(view.kind, BodyKind::Json);
        assert!(
            view.structured
                .unwrap()
                .contains("JSON could not be parsed")
        );
    }

    #[test]
    fn empty_bodies_are_labeled_in_the_structured_view() {
        let (body, headers) = body(b"", "application/json");
        let view = analyze_body(&body, &headers).unwrap();
        assert_eq!(view.structured.as_deref(), Some("(empty)"));
    }

    #[test]
    fn markups_keep_script_bodies_and_ignore_case_in_closing_tags() {
        let (html_body, headers) = body(
            b"<html><script>if (a < b) { run(); }</SCRIPT><p>Hi</p></html>",
            "text/html",
        );
        let view = analyze_body(&html_body, &headers).unwrap();
        assert!(view.display.contains("if (a < b) { run(); }"));
        assert!(view.display.contains("<p>"));
        assert!(view.display.contains("Hi"));
    }
}
