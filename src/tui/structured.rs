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
    /// Structured 面板使用的结构化表示。
    pub structured: Option<String>,
    /// 展示文本是否为二进制预览。
    pub binary: bool,
    /// 解码说明。
    pub notes: Vec<String>,
}

/// 解码正文并准备其展示与结构化表示。
pub(crate) fn analyze_body(body: &Body, headers: &[Header]) -> Result<BodyView, BodyError> {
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
            structured: Some("(empty)".to_owned()),
            binary,
            notes,
        });
    }
    let kind = classify_body(&media_type, &display, binary);
    let mut structured = None;

    match kind {
        BodyKind::Json => match serde_json::from_str::<Value>(display.trim()) {
            Ok(value) => {
                display = serde_json::to_string_pretty(&value).unwrap_or(display);
                structured = Some(json_tree(&value));
            }
            Err(error) => {
                structured = Some(format!("JSON could not be parsed: {error}"));
            }
        },
        BodyKind::Xml | BodyKind::Html => {
            if display.len() <= MAX_MARKUP_PRETTY_BYTES {
                display = pretty_markup(&display, kind == BodyKind::Html);
                structured = Some(display.clone());
            } else {
                notes.push(format!(
                    "Markup is larger than {MAX_MARKUP_PRETTY_BYTES} bytes; pretty-printing was skipped."
                ));
                structured = Some(display.clone());
            }
        }
        BodyKind::Form => {
            structured = Some(form_fields(&display));
        }
        BodyKind::Multipart => {
            if let Some(content_type) = content_type
                && let Some(boundary) = content_type_parameter(content_type, "boundary")
            {
                let payload = body::decode_payload(body, headers)?;
                structured = Some(multipart_parts(&payload.bytes, &boundary));
            } else {
                structured = Some("Multipart body: boundary parameter is missing.".to_owned());
            }
        }
        BodyKind::Text => {
            structured = Some(display.clone());
        }
        BodyKind::Binary => {}
    }

    Ok(BodyView {
        kind,
        display,
        structured,
        binary,
        notes,
    })
}

/// 为记录渲染结构化详情面板。
pub(crate) fn structured_text(record: &Record) -> Result<String, BodyError> {
    let mut output = String::new();
    writeln!(output, "Request").ok();
    if let Some(section) = query_parameters(&record.client_request_url) {
        output.push_str(&section);
    }
    if let Some(section) = request_cookies(&record.request.headers) {
        output.push_str(&section);
    }
    write_structured_body(
        &mut output,
        "Request body",
        record.request.body.as_ref(),
        &record.request.headers,
    )?;

    output.push('\n');
    writeln!(output, "Response").ok();
    match &record.response {
        Some(response) => {
            writeln!(output, "Status: {}", response.status_code).ok();
            if let Some(section) = response_cookies(&response.headers) {
                output.push_str(&section);
            }
            write_structured_body(
                &mut output,
                "Response body",
                response.body.as_ref(),
                &response.headers,
            )?;
        }
        None => {
            writeln!(output, "  not received").ok();
        }
    }
    Ok(output)
}

/// 写出请求或响应正文的类型与大小描述、结构化内容或二进制提示，以及解码说明。
fn write_structured_body(
    output: &mut String,
    label: &str,
    body: Option<&Body>,
    headers: &[Header],
) -> Result<(), BodyError> {
    let Some(body) = body else {
        writeln!(output, "{label}: none").ok();
        return Ok(());
    };
    let view = analyze_body(body, headers)?;
    writeln!(
        output,
        "{label}: {} ({})",
        view.kind.label(),
        body_description(body)
    )
    .ok();
    if let Some(structured) = view.structured {
        output.push_str(&structured);
        if !structured.ends_with('\n') {
            output.push('\n');
        }
    } else if view.binary {
        writeln!(output, "  Binary body; see the Request/Response pane.").ok();
    }
    for note in view.notes {
        writeln!(output, "Note: {note}").ok();
    }
    Ok(())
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

/// 依据媒体类型、二进制标志和内容嗅探确定正文类别（JSON、XML、HTML、表单、multipart 或文本）。
fn classify_body(media_type: &str, content: &str, binary: bool) -> BodyKind {
    if media_type == "application/json"
        || media_type == "text/json"
        || media_type.ends_with("+json")
    {
        return BodyKind::Json;
    }
    if media_type == "text/html" || media_type == "application/xhtml+xml" {
        return BodyKind::Html;
    }
    if media_type == "application/xml" || media_type == "text/xml" || media_type.ends_with("+xml") {
        return BodyKind::Xml;
    }
    if media_type == "application/x-www-form-urlencoded" {
        return BodyKind::Form;
    }
    if media_type.starts_with("multipart/") {
        return BodyKind::Multipart;
    }
    if binary {
        return BodyKind::Binary;
    }
    let trimmed = content.trim_start();
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && serde_json::from_str::<Value>(trimmed).is_ok()
    {
        return BodyKind::Json;
    }
    if trimmed.starts_with('<') {
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("<!doctype html") || lower.contains("<html") {
            return BodyKind::Html;
        }
        return BodyKind::Xml;
    }
    BodyKind::Text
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

/// 生成 JSON 值的树状文本，限制节点数和嵌套深度，并在发生截断时标记。
fn json_tree(value: &Value) -> String {
    let mut output = String::new();
    let mut remaining = MAX_JSON_TREE_NODES;
    let mut truncated = false;
    match value {
        Value::Object(map) => {
            writeln!(output, "JSON tree (object, {} keys)", map.len()).ok();
            write_json_children(
                &mut output,
                map.iter()
                    .map(|(key, value)| (json_key(key), value))
                    .collect::<Vec<_>>(),
                1,
                &mut remaining,
                &mut truncated,
            );
        }
        Value::Array(items) => {
            writeln!(output, "JSON tree (array, {} items)", items.len()).ok();
            write_json_children(
                &mut output,
                items
                    .iter()
                    .enumerate()
                    .map(|(index, value)| (format!("[{index}]"), value))
                    .collect::<Vec<_>>(),
                1,
                &mut remaining,
                &mut truncated,
            );
        }
        other => {
            writeln!(output, "JSON tree: {}", json_value(other)).ok();
        }
    }
    if truncated {
        writeln!(output, "… tree truncated").ok();
    }
    output
}

/// 递归写出对象或数组的子节点，按传入深度缩进并消耗节点预算，超出限制时标记截断。
fn write_json_children(
    output: &mut String,
    children: Vec<(String, &Value)>,
    depth: usize,
    remaining: &mut usize,
    truncated: &mut bool,
) {
    for (label, value) in children {
        if *remaining == 0 {
            *truncated = true;
            break;
        }
        *remaining -= 1;
        let indent = "  ".repeat(depth);
        match value {
            Value::Object(map) => {
                writeln!(output, "{indent}{label}: object ({} keys)", map.len()).ok();
                if depth >= MAX_JSON_TREE_DEPTH {
                    *truncated = true;
                } else {
                    write_json_children(
                        output,
                        map.iter()
                            .map(|(key, value)| (json_key(key), value))
                            .collect(),
                        depth + 1,
                        remaining,
                        truncated,
                    );
                }
            }
            Value::Array(items) => {
                writeln!(output, "{indent}{label}: array ({} items)", items.len()).ok();
                if depth >= MAX_JSON_TREE_DEPTH {
                    *truncated = true;
                } else {
                    write_json_children(
                        output,
                        items
                            .iter()
                            .enumerate()
                            .map(|(index, value)| (format!("[{index}]"), value))
                            .collect(),
                        depth + 1,
                        remaining,
                        truncated,
                    );
                }
            }
            other => {
                writeln!(output, "{indent}{label}: {}", json_value(other)).ok();
            }
        }
    }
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
        if let Some(tag) = raw_tag.clone() {
            let lower = input[index..].to_ascii_lowercase();
            let needle = format!("</{tag}");
            if let Some(relative) = lower.find(&needle) {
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
    fn json_gets_pretty_display_and_tree() {
        let (body, headers) = body(br#"{"a":1,"items":[true,{"x":"y"}]}"#, "application/json");
        let view = analyze_body(&body, &headers).unwrap();

        assert_eq!(view.kind, BodyKind::Json);
        assert!(view.display.contains("\n  \"a\": 1"));
        let tree = view.structured.unwrap();
        assert!(tree.contains("JSON tree (object, 2 keys)"));
        assert!(tree.contains("\"items\": array (2 items)"));
        assert!(tree.contains("[1]: object (1 keys)"));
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
}
