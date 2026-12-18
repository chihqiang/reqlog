use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Context {
    #[default]
    Normal,
    Headers,
    Json,
    JsonTree,
    Markup,
    PlainBody,
}

#[derive(Clone, Copy)]
enum BodyMode {
    Json,
    Markup,
    Plain,
    None,
}

/// 构建带样式的详情行并应用当前搜索高亮。
pub(crate) fn styled_detail_text(text: &str, search: &str) -> Text<'static> {
    let needle = search.trim().to_ascii_lowercase();
    let mut context = Context::Normal;
    let mut lines = Vec::new();
    for raw in text.lines() {
        let spans = style_line(raw, &mut context);
        let spans = if needle.is_empty() {
            spans
        } else {
            apply_search(spans, raw, &needle)
        };
        lines.push(Line::from(spans));
    }
    Text::from(lines)
}

/// 根据行首标题、缩进和当前上下文（请求头、JSON、标记语言等）为详情文本行生成带样式的 spans，并更新解析上下文。
fn style_line(raw: &str, context: &mut Context) -> Vec<Span<'static>> {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() {
        *context = Context::Normal;
        return Vec::new();
    }
    let leading_len = raw.len() - trimmed.len();

    if leading_len == 0 {
        if matches!(
            trimmed,
            "Request" | "Response" | "Timeline" | "Upstream connection" | "Error"
        ) {
            *context = Context::Normal;
            return vec![Span::styled(raw.to_owned(), heading_style())];
        }
        if trimmed == "Headers:" {
            *context = Context::Headers;
            return vec![Span::styled(raw.to_owned(), subheading_style())];
        }
        if trimmed.starts_with("JSON tree") {
            *context = Context::JsonTree;
            return vec![Span::styled(raw.to_owned(), subheading_style())];
        }
        if is_field_heading(trimmed) {
            *context = Context::Normal;
            return vec![Span::styled(raw.to_owned(), subheading_style())];
        }
        if let Some(mode) = body_label_mode(raw) {
            *context = match mode {
                BodyMode::Json => Context::Json,
                BodyMode::Markup => Context::Markup,
                BodyMode::Plain => Context::PlainBody,
                BodyMode::None => Context::Normal,
            };
            return colon_label_spans(raw, section_label_style())
                .unwrap_or_else(|| vec![Span::raw(raw.to_owned())]);
        }
        if trimmed.starts_with("Note:") {
            *context = Context::Normal;
            return vec![Span::styled(raw.to_owned(), note_style())];
        }
    }

    match *context {
        Context::Headers => {
            if leading_len == 2 {
                return header_line_spans(raw);
            }
            *context = Context::Normal;
        }
        Context::Json => return json_spans(raw),
        Context::JsonTree => return json_spans(raw),
        Context::Markup => return markup_spans(raw),
        Context::PlainBody => return vec![Span::raw(raw.to_owned())],
        Context::Normal => {}
    }
    normal_spans(raw)
}

fn is_field_heading(line: &str) -> bool {
    [
        "Query parameters (",
        "Request cookies (",
        "Response cookies (",
        "Form fields (",
        "Multipart parts (",
    ]
    .iter()
    .any(|prefix| line.starts_with(prefix))
}

/// 从 `Request body` 或 `Response body` 标签解析正文类型，用于切换后续行的着色上下文。
fn body_label_mode(line: &str) -> Option<BodyMode> {
    let rest = line
        .strip_prefix("Request body")
        .or_else(|| line.strip_prefix("Response body"))?;
    if let Some(start) = rest.find('[')
        && let Some(end) = rest[start + 1..].find(']')
    {
        let tag = &rest[start + 1..start + 1 + end];
        return Some(match tag {
            "JSON" => BodyMode::Json,
            "XML" | "HTML" => BodyMode::Markup,
            _ => BodyMode::Plain,
        });
    }
    let rest = rest.strip_prefix(':')?;
    let kind = rest.trim_start().split([' ', '(']).next().unwrap_or("");
    Some(match kind {
        "JSON" => BodyMode::Json,
        "XML" | "HTML" => BodyMode::Markup,
        "none" => BodyMode::None,
        "text" | "form" | "multipart" | "binary" => BodyMode::Plain,
        _ => return None,
    })
}

/// 为普通上下文中的行应用时间线、请求行、标签、键值或占位符样式。
fn normal_spans(raw: &str) -> Vec<Span<'static>> {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() {
        return vec![Span::raw(raw.to_owned())];
    }
    if let Some(spans) = timeline_spans(raw) {
        return spans;
    }
    if let Some(spans) = request_line_spans(raw) {
        return spans;
    }
    if let Some(spans) = colon_label_spans(raw, label_style()) {
        return spans;
    }
    if let Some(spans) = equals_spans(raw) {
        return spans;
    }
    if trimmed == "none" || trimmed == "not recorded" || trimmed == "(none)" {
        return vec![Span::styled(raw.to_owned(), dim_style())];
    }
    vec![Span::raw(raw.to_owned())]
}

/// 为两空格缩进的时间线行区分时间、说明文字和 `not recorded` 占位符并应用对应样式。
fn timeline_spans(raw: &str) -> Option<Vec<Span<'static>>> {
    let leading = raw.len() - raw.trim_start().len();
    if leading != 2 {
        return None;
    }
    let trimmed = raw.trim_start();
    let (time, rest_start) = if let Some(index) = trimmed.find(" ms  ") {
        (&trimmed[..index + 3], index + 5)
    } else if trimmed.starts_with("not recorded  ") {
        ("not recorded", "not recorded  ".len())
    } else {
        return None;
    };
    let mut spans = vec![Span::raw(raw[..leading].to_owned())];
    spans.push(Span::styled(
        time.to_owned(),
        if time == "not recorded" {
            dim_style()
        } else {
            time_style()
        },
    ));
    let rest = &trimmed[rest_start..];
    if !rest.is_empty() {
        spans.push(Span::raw("  ".to_owned()));
        spans.push(Span::styled(
            rest.to_owned(),
            Style::default().fg(Color::Gray),
        ));
    }
    Some(spans)
}

/// 识别两空格缩进且以 HTTP 方法开头的请求行，并单独为方法着色。
fn request_line_spans(raw: &str) -> Option<Vec<Span<'static>>> {
    let leading = raw.len() - raw.trim_start().len();
    if leading != 2 {
        return None;
    }
    let trimmed = raw.trim_start();
    let (method, rest) = trimmed.split_once(' ')?;
    if !matches!(
        method,
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" | "CONNECT" | "TRACE"
    ) {
        return None;
    }
    Some(vec![
        Span::raw(raw[..leading].to_owned()),
        Span::styled(method.to_owned(), method_style(method)),
        Span::raw(format!(" {rest}")),
    ])
}

/// 将带缩进的 `标签: 值` 行拆分为标签、冒号和值，并按标签类型为值着色。
fn colon_label_spans(raw: &str, label_style: Style) -> Option<Vec<Span<'static>>> {
    let leading = raw.len() - raw.trim_start().len();
    let trimmed = raw.trim_start();
    let (label, _) = trimmed.split_once(':')?;
    let label_end = leading + label.len();
    let value = &raw[label_end + 1..];
    let value_style = value_style_for_label(label.trim(), value);
    let mut spans = Vec::new();
    if leading > 0 {
        spans.push(Span::raw(raw[..leading].to_owned()));
    }
    spans.push(Span::styled(
        raw[leading..label_end].to_owned(),
        label_style,
    ));
    spans.push(Span::styled(":".to_owned(), punctuation_style()));
    if !value.is_empty() {
        spans.push(Span::styled(value.to_owned(), value_style));
    }
    Some(spans)
}

fn equals_spans(raw: &str) -> Option<Vec<Span<'static>>> {
    let leading = raw.len() - raw.trim_start().len();
    if leading == 0 {
        return None;
    }
    let trimmed = raw.trim_start();
    let (name, value) = trimmed.split_once(" = ")?;
    Some(vec![
        Span::raw(raw[..leading].to_owned()),
        Span::styled(name.to_owned(), key_style()),
        Span::styled(" = ".to_owned(), punctuation_style()),
        Span::raw(value.to_owned()),
    ])
}

/// 为两空格缩进的请求头行着色头名称与冒号，`(none)` 则显示为暗色占位符。
fn header_line_spans(raw: &str) -> Vec<Span<'static>> {
    let trimmed = raw.trim_start();
    if trimmed == "(none)" {
        return vec![Span::styled(raw.to_owned(), dim_style())];
    }
    let Some((name, value)) = trimmed.split_once(':') else {
        return vec![Span::raw(raw.to_owned())];
    };
    let leading = raw.len() - trimmed.len();
    let name_end = leading + name.len();
    let mut spans = Vec::new();
    if leading > 0 {
        spans.push(Span::raw(raw[..leading].to_owned()));
    }
    spans.push(Span::styled(
        raw[leading..name_end].to_owned(),
        header_name_style(),
    ));
    spans.push(Span::styled(":".to_owned(), punctuation_style()));
    spans.push(Span::raw(value.to_owned()));
    spans
}

/// 根据标签名或值内容为字段值选择状态、方法、状态码、时间或暗色样式。
fn value_style_for_label(label: &str, value: &str) -> Style {
    let trimmed = value.trim();
    match label {
        "State" => match trimmed.to_ascii_lowercase().as_str() {
            "completed" => Style::default().fg(Color::LightGreen),
            "pending" => Style::default().fg(Color::Yellow),
            "error" => Style::default().fg(Color::LightRed),
            _ => Style::default(),
        },
        "Method" => method_style(trimmed),
        "Status" => trimmed.parse::<u16>().map(status_style).unwrap_or_default(),
        "Duration" => time_style(),
        _ if trimmed == "none" || trimmed == "not recorded" || trimmed == "(none)" => dim_style(),
        _ if trimmed.ends_with(" ms") => time_style(),
        _ => Style::default(),
    }
}

/// 对 JSON 文本做轻量词法扫描，分别为键、字符串、数字、关键字、类型名和标点生成样式。
fn json_spans(raw: &str) -> Vec<Span<'static>> {
    let bytes = raw.as_bytes();
    let mut spans = Vec::new();
    let mut plain = String::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'"' {
            flush_plain(&mut spans, &mut plain);
            let start = index;
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'\\' {
                    index += 1;
                    if index < bytes.len() {
                        let character = raw[index..].chars().next().unwrap_or('\0');
                        index += character.len_utf8();
                    }
                } else if bytes[index] == b'"' {
                    index += 1;
                    break;
                } else {
                    index += 1;
                }
            }
            let mut after = index;
            while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                after += 1;
            }
            let style = if bytes.get(after) == Some(&b':') {
                key_style()
            } else {
                string_style()
            };
            spans.push(Span::styled(raw[start..index].to_owned(), style));
        } else if matches!(byte, b'{' | b'}' | b'[' | b']' | b',' | b':') {
            flush_plain(&mut spans, &mut plain);
            spans.push(Span::styled(
                raw[index..index + 1].to_owned(),
                punctuation_style(),
            ));
            index += 1;
        } else if byte == b'-' && bytes.get(index + 1).is_some_and(u8::is_ascii_digit)
            || byte.is_ascii_digit()
        {
            flush_plain(&mut spans, &mut plain);
            let start = index;
            index += 1;
            while index < bytes.len()
                && matches!(bytes[index], b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E')
            {
                index += 1;
            }
            spans.push(Span::styled(raw[start..index].to_owned(), number_style()));
        } else if let Some(keyword) = keyword_at(raw, index) {
            flush_plain(&mut spans, &mut plain);
            spans.push(Span::styled(
                keyword.to_owned(),
                if keyword == "null" {
                    dim_style()
                } else {
                    keyword_style()
                },
            ));
            index += keyword.len();
        } else if let Some(kind) = json_typename_at(raw, index) {
            flush_plain(&mut spans, &mut plain);
            spans.push(Span::styled(kind.to_owned(), type_style()));
            index += kind.len();
        } else {
            let character = raw[index..].chars().next().unwrap_or('\0');
            plain.push(character);
            index += character.len_utf8();
        }
    }
    flush_plain(&mut spans, &mut plain);
    if spans.is_empty() {
        spans.push(Span::raw(raw.to_owned()));
    }
    spans
}

fn flush_plain(spans: &mut Vec<Span<'static>>, plain: &mut String) {
    if !plain.is_empty() {
        spans.push(Span::raw(std::mem::take(plain)));
    }
}

fn keyword_at(raw: &str, index: usize) -> Option<&'static str> {
    for keyword in ["true", "false", "null"] {
        if raw[index..].starts_with(keyword) && word_boundary(raw.as_bytes(), index + keyword.len())
        {
            return Some(keyword);
        }
    }
    None
}

fn json_typename_at(raw: &str, index: usize) -> Option<&'static str> {
    for keyword in ["array", "object"] {
        if raw[index..].starts_with(keyword) && word_boundary(raw.as_bytes(), index + keyword.len())
        {
            return Some(keyword);
        }
    }
    None
}

fn word_boundary(bytes: &[u8], index: usize) -> bool {
    bytes
        .get(index)
        .is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_')
}

/// 将标记语言文本拆分为普通文本和标签，并对标签调用 [`append_markup_tag`] 着色。
fn markup_spans(raw: &str) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut index = 0;
    while index < raw.len() {
        let Some(relative) = raw[index..].find('<') else {
            spans.push(Span::raw(raw[index..].to_owned()));
            break;
        };
        let start = index + relative;
        if start > index {
            spans.push(Span::raw(raw[index..start].to_owned()));
        }
        let Some(end) = find_tag_end(raw, start) else {
            spans.push(Span::raw(raw[start..].to_owned()));
            break;
        };
        append_markup_tag(&mut spans, &raw[start..=end]);
        index = end + 1;
    }
    if spans.is_empty() {
        spans.push(Span::raw(raw.to_owned()));
    }
    spans
}

/// 查找标签结束的 `>` 位置，忽略引号内的字符。
fn find_tag_end(raw: &str, start: usize) -> Option<usize> {
    let bytes = raw.as_bytes();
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

/// 将一个标签拆分为名称、属性、字符串值和标点并追加带样式的 spans；注释和声明使用注释样式。
fn append_markup_tag(spans: &mut Vec<Span<'static>>, tag: &str) {
    if tag.starts_with("<!--") || tag.starts_with("<!") || tag.starts_with("<?") {
        spans.push(Span::styled(tag.to_owned(), note_style()));
        return;
    }
    let mut index = if tag.starts_with("</") {
        spans.push(Span::styled("</".to_owned(), punctuation_style()));
        2
    } else {
        spans.push(Span::styled("<".to_owned(), punctuation_style()));
        1
    };
    let name_start = index;
    while index < tag.len()
        && !tag.as_bytes()[index].is_ascii_whitespace()
        && !matches!(tag.as_bytes()[index], b'/' | b'>')
    {
        index += 1;
    }
    if index > name_start {
        spans.push(Span::styled(
            tag[name_start..index].to_owned(),
            tag_name_style(),
        ));
    }

    while index < tag.len() {
        let byte = tag.as_bytes()[index];
        if byte.is_ascii_whitespace() {
            let start = index;
            while index < tag.len() && tag.as_bytes()[index].is_ascii_whitespace() {
                index += 1;
            }
            spans.push(Span::raw(tag[start..index].to_owned()));
        } else if tag[index..].starts_with("/>") {
            spans.push(Span::styled("/>".to_owned(), punctuation_style()));
            index += 2;
        } else if byte == b'>' {
            spans.push(Span::styled(">".to_owned(), punctuation_style()));
            index += 1;
        } else if byte == b'=' {
            spans.push(Span::styled("=".to_owned(), punctuation_style()));
            index += 1;
        } else if byte == b'"' || byte == b'\'' {
            let start = index;
            let quote_byte = byte;
            index += 1;
            while index < tag.len() {
                if tag.as_bytes()[index] == quote_byte {
                    index += 1;
                    break;
                }
                index += 1;
            }
            spans.push(Span::styled(tag[start..index].to_owned(), string_style()));
        } else {
            let start = index;
            while index < tag.len()
                && !tag.as_bytes()[index].is_ascii_whitespace()
                && !matches!(tag.as_bytes()[index], b'=' | b'/' | b'>' | b'"' | b'\'')
            {
                index += 1;
            }
            if index == start {
                index += 1;
            }
            spans.push(Span::styled(
                tag[start..index].to_owned(),
                attribute_name_style(),
            ));
        }
    }
}

/// 在已着色的 spans 上按不区分大小写的搜索词切分并高亮匹配片段，未匹配部分保留原样式。
fn apply_search(spans: Vec<Span<'static>>, raw: &str, needle: &str) -> Vec<Span<'static>> {
    let mut ranges = Vec::new();
    let lowered = raw.to_ascii_lowercase();
    let mut start = 0;
    while let Some(relative) = lowered[start..].find(needle) {
        let match_start = start + relative;
        let match_end = match_start + needle.len();
        ranges.push((match_start, match_end));
        start = match_end;
    }
    if ranges.is_empty() {
        return spans;
    }

    let mut boundaries = Vec::new();
    let mut offset = 0;
    for span in &spans {
        boundaries.push(offset);
        offset += span.content.len();
        boundaries.push(offset);
    }
    for &(start, end) in &ranges {
        boundaries.push(start);
        boundaries.push(end);
    }
    boundaries.sort_unstable();
    boundaries.dedup();

    let mut result = Vec::new();
    let mut span_index = 0;
    let mut span_start = 0;
    for pair in boundaries.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start == end {
            continue;
        }
        while span_index < spans.len() && start >= span_start + spans[span_index].content.len() {
            span_start += spans[span_index].content.len();
            span_index += 1;
        }
        let base_style = spans
            .get(span_index)
            .map_or(Style::default(), |span| span.style);
        let matched = ranges
            .iter()
            .any(|&(match_start, match_end)| start >= match_start && end <= match_end);
        let style = if matched { search_style() } else { base_style };
        result.push(Span::styled(raw[start..end].to_owned(), style));
    }
    result
}

fn heading_style() -> Style {
    Style::default()
        .fg(Color::LightCyan)
        .add_modifier(Modifier::BOLD)
}

fn subheading_style() -> Style {
    Style::default()
        .fg(Color::LightBlue)
        .add_modifier(Modifier::BOLD)
}

fn section_label_style() -> Style {
    Style::default()
        .fg(Color::LightBlue)
        .add_modifier(Modifier::BOLD)
}

fn label_style() -> Style {
    Style::default().fg(Color::LightBlue)
}

fn header_name_style() -> Style {
    Style::default().fg(Color::Cyan)
}

fn key_style() -> Style {
    Style::default().fg(Color::LightCyan)
}

fn string_style() -> Style {
    Style::default().fg(Color::LightGreen)
}

fn number_style() -> Style {
    Style::default().fg(Color::LightYellow)
}

fn keyword_style() -> Style {
    Style::default().fg(Color::LightMagenta)
}

fn type_style() -> Style {
    Style::default().fg(Color::LightBlue)
}

fn tag_name_style() -> Style {
    Style::default()
        .fg(Color::LightCyan)
        .add_modifier(Modifier::BOLD)
}

fn attribute_name_style() -> Style {
    Style::default().fg(Color::LightYellow)
}

fn punctuation_style() -> Style {
    Style::default().fg(Color::DarkGray)
}

fn time_style() -> Style {
    Style::default().fg(Color::LightYellow)
}

fn dim_style() -> Style {
    Style::default().fg(Color::DarkGray)
}

fn note_style() -> Style {
    Style::default().fg(Color::Gray)
}

fn search_style() -> Style {
    Style::default()
        .fg(Color::Black)
        .bg(Color::Yellow)
        .add_modifier(Modifier::BOLD)
}

fn method_style(method: &str) -> Style {
    let color = match method {
        "GET" => Color::LightCyan,
        "POST" => Color::LightGreen,
        "PUT" => Color::LightYellow,
        "PATCH" => Color::LightMagenta,
        "DELETE" => Color::LightRed,
        "OPTIONS" => Color::LightBlue,
        _ => Color::Gray,
    };
    Style::default().fg(color).add_modifier(Modifier::BOLD)
}

fn status_style(status: u16) -> Style {
    let color = match status {
        200..=299 => Color::LightGreen,
        300..=399 => Color::LightYellow,
        400..=499 => Color::LightRed,
        500..=599 => Color::Red,
        _ => Color::Gray,
    };
    Style::default().fg(color)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    fn find_line<'a>(text: &'a Text<'static>, needle: &str) -> &'a Line<'static> {
        text.lines
            .iter()
            .find(|line| line_text(line).contains(needle))
            .unwrap_or_else(|| panic!("line containing {needle:?} was not found"))
    }

    #[test]
    fn headings_labels_and_values_get_distinct_styles() {
        let text = styled_detail_text(
            "State: completed\n\nRequest\n  GET http://example.com\n",
            "",
        );
        let heading = find_line(&text, "Request");
        assert_eq!(heading.spans[0].style.fg, Some(Color::LightCyan));
        assert!(heading.spans[0].style.add_modifier.contains(Modifier::BOLD));

        let state = find_line(&text, "State:");
        assert_eq!(state.spans[0].content.as_ref(), "State");
        assert_eq!(state.spans[0].style.fg, Some(Color::LightBlue));
        assert_eq!(state.spans[2].style.fg, Some(Color::LightGreen));

        let request_line = find_line(&text, "GET");
        assert_eq!(request_line.spans[1].content.as_ref(), "GET");
        assert_eq!(request_line.spans[1].style.fg, Some(Color::LightCyan));
    }

    #[test]
    fn json_and_json_tree_lines_are_syntax_colored() {
        let text = styled_detail_text(
            "Request\nRequest body [JSON]: 12 bytes\n{\n  \"name\": \"Alice\",\n  \"count\": 2\n}\n",
            "",
        );
        let key = find_line(&text, "\"name\"");
        assert!(key.spans.iter().any(|span| {
            span.content.as_ref() == "\"name\"" && span.style.fg == Some(Color::LightCyan)
        }));
        assert!(key.spans.iter().any(|span| {
            span.content.as_ref() == "\"Alice\"" && span.style.fg == Some(Color::LightGreen)
        }));

        let tree = styled_detail_text("JSON tree (object, 2 keys)\n  \"count\": 2\n", "");
        assert!(
            tree.lines[0].spans[0]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert!(tree.lines[1].spans.iter().any(|span| {
            span.content.as_ref() == "2" && span.style.fg == Some(Color::LightYellow)
        }));
    }

    #[test]
    fn headers_and_markup_are_highlighted() {
        let text = styled_detail_text(
            "Request\nHeaders:\n  content-type: application/json\n\n<div class=\"box\">Hi</div>\n",
            "",
        );
        let header = find_line(&text, "content-type:");
        assert_eq!(header.spans[1].content.as_ref(), "content-type");
        assert_eq!(header.spans[1].style.fg, Some(Color::Cyan));

        let markup = styled_detail_text(
            "Request body [HTML]: 20 bytes\n<div class=\"box\">Hi</div>\n",
            "",
        );
        let tag = find_line(&markup, "<div");
        assert!(tag.spans.iter().any(|span| {
            span.content.as_ref() == "div" && span.style.fg == Some(Color::LightCyan)
        }));
        assert!(tag.spans.iter().any(|span| {
            span.content.as_ref() == "\"box\"" && span.style.fg == Some(Color::LightGreen)
        }));
    }

    #[test]
    fn search_highlights_over_the_semantic_styles() {
        let text = styled_detail_text("  \"name\": \"Alice\"\n", "alice");
        let line = &text.lines[0];
        let matched = line
            .spans
            .iter()
            .find(|span| span.content.as_ref() == "Alice")
            .expect("the matched span should be split out");
        assert_eq!(matched.style.bg, Some(Color::Yellow));
        assert_eq!(matched.style.fg, Some(Color::Black));
    }

    #[test]
    fn styled_lines_reconstruct_the_plain_detail_text() {
        let text = [
            "Record: rec-1",
            "State: completed",
            "",
            "Timeline",
            "  0 ms  request entered",
            "  not recorded  response complete",
            "",
            "Request",
            "  GET http://example.com/path",
            "HTTP version: HTTP/1.1",
            "Headers:",
            "  content-type: application/json",
            "",
            "Request body [JSON]: 21 bytes",
            "{",
            "  \"name\": \"Alice\",",
            "  \"n\": 2",
            "}",
            "Note: example",
        ]
        .join("\n");
        for search in ["", "Alice", "content-type", "response", "Request"] {
            let styled = styled_detail_text(&text, search);
            let rebuilt = styled
                .lines
                .iter()
                .map(line_text)
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(rebuilt, text, "search={search:?}");
        }
    }

    #[test]
    fn malformed_json_with_a_unicode_escape_keeps_all_characters() {
        let text = "Request body [JSON]: 30 bytes\n{\"escaped\":\"\\é\", \"n\": 1}";
        let styled = styled_detail_text(text, "");
        let rebuilt = styled
            .lines
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(rebuilt, text);
    }
}
