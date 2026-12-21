use base64::Engine as _;

use crate::config::limits::CURL_INLINE_BODY_BYTES;
use crate::record::{ConnectionType, Header, Record};

const HEREDOC_DELIMITER: &str = "REQLOG_BODY";

/// 根据记录的请求信息生成可执行的 curl 命令文本。
///
/// 使用记录的上游 URL（反向代理改写时）并在 Host 重写时替换 Host 头；固定原始 HTTP 版本，
/// 抑制 curl 自动添加而原始请求未包含的默认头；文本正文直接以 `--data-raw '...'` 嵌入，
/// 二进制正文使用 base64 管道，超过行内长度上限的正文使用 base64 heredoc 通过标准输入传给 curl。
pub(crate) fn curl_command(record: &Record) -> String {
    let (decoded_body, body_error) = match record
        .request
        .body
        .as_ref()
        .map(|body| body.decoded_bytes())
    {
        Some(Ok(bytes)) if !bytes.is_empty() => (Some(bytes), None),
        Some(Err(error)) => (None, Some(error.to_string())),
        _ => (None, None),
    };
    let method = record.request.method.as_str();
    let head_with_body = method == "HEAD" && decoded_body.is_some();
    let sends_body = decoded_body.is_some() && !head_with_body;
    let request_body_pending =
        record.request.body.is_some() && record.timing.request_sent_ms.is_none();

    let mut command = String::from("curl");
    append_http_version_flag(&mut command, &record.http_version);
    match method {
        "HEAD" => command.push_str(" -I"),
        "GET" if !sends_body => {}
        _ => {
            command.push_str(" -X ");
            command.push_str(&shell_word(method));
        }
    }
    command.push(' ');
    let target_url = record
        .upstream_url
        .as_deref()
        .filter(|url| !url.is_empty())
        .unwrap_or(&record.client_request_url);
    command.push_str(&shell_quote(target_url));

    let host_override = record
        .host_rewrite
        .as_ref()
        .map(|rewrite| rewrite.upstream_host.as_str());
    let has_header = |name: &str| {
        record
            .request
            .headers
            .iter()
            .any(|header| header.name.eq_ignore_ascii_case(name))
    };
    let connection_tokens = connection_header_tokens(&record.request.headers);
    let preserve_upgrade = record.connection_type == ConnectionType::WebSocket;
    let mut host_emitted = false;
    for header in &record.request.headers {
        if header.name.eq_ignore_ascii_case("content-length") {
            if !sends_body && header.value.trim() == "0" {
                command.push_str(" -H 'Content-Length: 0'");
            }
            continue;
        }
        if header.name.eq_ignore_ascii_case("host")
            && let Some(host) = host_override
        {
            if !host_emitted {
                command.push_str(" -H ");
                command.push_str(&shell_quote(&format!("Host: {host}")));
                host_emitted = true;
            }
            continue;
        }
        if skip_header(&header.name, preserve_upgrade)
            || (!preserve_upgrade
                && connection_tokens
                    .iter()
                    .any(|token| header.name.eq_ignore_ascii_case(token)))
        {
            continue;
        }
        command.push_str(" -H ");
        command.push_str(&shell_quote(&format!("{}: {}", header.name, header.value)));
    }
    if let Some(host) = host_override
        && !host_emitted
    {
        command.push_str(" -H ");
        command.push_str(&shell_quote(&format!("Host: {host}")));
    }
    if !has_header("user-agent") {
        command.push_str(" -H 'User-Agent:'");
    }
    if !has_header("accept") {
        command.push_str(" -H 'Accept:'");
    }
    if sends_body {
        if !has_header("content-type") {
            command.push_str(" -H 'Content-Type:'");
        }
        if !has_header("expect") {
            command.push_str(" -H 'Expect:'");
        }
    }

    let mut output = command;
    if sends_body && let Some(bytes) = decoded_body {
        if bytes.len() > CURL_INLINE_BODY_BYTES {
            output.push_str(" --data-binary @-");
            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let mut heredoc = format!("base64 -d <<'{HEREDOC_DELIMITER}' | {output}\n");
            append_wrapped_base64(&mut heredoc, &encoded);
            heredoc.push_str(HEREDOC_DELIMITER);
            output = heredoc;
        } else if let Ok(text) = std::str::from_utf8(&bytes)
            && can_inline_text(text)
        {
            output.push_str(" --data-raw ");
            output.push_str(&shell_quote(text));
        } else {
            output.push_str(" --data-binary @-");
            let data_base64 = record
                .request
                .body
                .as_ref()
                .map(|body| body.data_base64.as_str())
                .unwrap_or_default();
            output = format!(
                "printf '%s' {} | base64 -d | {output}",
                shell_quote(data_base64)
            );
        }
    }
    if let Some(error) = body_error {
        output.push_str("\n# note: request body could not be decoded: ");
        output.push_str(&error.replace('\n', " "));
    }
    if head_with_body {
        output.push_str(
            "\n# note: curl -I cannot send a HEAD request body; the captured body was omitted",
        );
    }
    if request_body_pending {
        output.push_str(
            "\n# note: request body may still be in progress; the captured body could be incomplete",
        );
    }
    if let Some(body) = &record.request.body
        && body.truncated
    {
        let detail = match body.total_bytes {
            Some(total) => format!("{} of {total} bytes captured", body.captured_bytes),
            None => format!("{} bytes captured", body.captured_bytes),
        };
        output.push_str("\n# note: request body was truncated in the captured record (");
        output.push_str(&detail);
        output.push(')');
    }
    output
}

fn can_inline_text(text: &str) -> bool {
    text.chars()
        .all(|character| !character.is_control() || matches!(character, '\n' | '\t'))
}

/// 仅当方法名由安全字符组成时原样输出，否则使用单引号转义。
fn shell_word(text: &str) -> String {
    if !text.is_empty()
        && text.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.')
        })
    {
        text.to_owned()
    } else {
        shell_quote(text)
    }
}

fn append_http_version_flag(command: &mut String, http_version: &str) {
    let flag = match http_version {
        "HTTP/0.9" => " --http0.9",
        "HTTP/1.0" => " --http1.0",
        "HTTP/1.1" => " --http1.1",
        "HTTP/2" | "HTTP/2.0" => " --http2",
        "HTTP/3" | "HTTP/3.0" => " --http3",
        _ => "",
    };
    command.push_str(flag);
}

fn skip_header(name: &str, preserve_upgrade: bool) -> bool {
    name.starts_with(':')
        || (!preserve_upgrade
            && (name.eq_ignore_ascii_case("connection") || name.eq_ignore_ascii_case("upgrade")))
        || name.eq_ignore_ascii_case("transfer-encoding")
        || name.eq_ignore_ascii_case("proxy-connection")
        || name.eq_ignore_ascii_case("proxy-authenticate")
        || name.eq_ignore_ascii_case("proxy-authorization")
        || name.eq_ignore_ascii_case("keep-alive")
        || name.eq_ignore_ascii_case("te")
        || name.eq_ignore_ascii_case("trailer")
}

fn connection_header_tokens(headers: &[Header]) -> Vec<String> {
    headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case("connection"))
        .flat_map(|header| header.value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect()
}

fn append_wrapped_base64(output: &mut String, encoded: &str) {
    for chunk in encoded.as_bytes().chunks(76) {
        output.push_str(std::str::from_utf8(chunk).expect("base64 output is ASCII"));
        output.push('\n');
    }
}

/// 使用 POSIX 单引号转义，把任意文本嵌入 shell 参数。
fn shell_quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    for character in text.chars() {
        if character == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(character);
        }
    }
    quoted.push('\'');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{
        Body, ConnectionType, Direction, Header, HostRewrite, RecordState, RequestData, Timing,
    };

    fn record(method: &str, headers: Vec<Header>, body: Option<&[u8]>) -> Record {
        Record {
            id: "rec".to_owned(),
            started_at: "2026-01-01T00:00:00Z".to_owned(),
            http_version: "HTTP/1.1".to_owned(),
            client_addr: "127.0.0.1:50000".to_owned(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Http,
            client_request_url: "http://example.com/path?q=a b".to_owned(),
            upstream_url: None,
            host_rewrite: None,
            state: RecordState::Pending,
            timing: Timing {
                request_sent_ms: Some(0),
                response_headers_ms: None,
                completed_ms: None,
            },
            connection: None,
            request: RequestData {
                method: method.to_owned(),
                headers,
                body: body.map(|bytes| Body {
                    data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                    captured_bytes: bytes.len() as u64,
                    total_bytes: Some(bytes.len() as u64),
                    truncated: false,
                }),
            },
            response: None,
            error: None,
            websocket: None,
        }
    }

    fn header(name: &str, value: &str) -> Header {
        Header {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    #[test]
    fn builds_get_curl_with_quoted_url_headers_and_version() {
        let record = record(
            "GET",
            vec![
                header("Accept", "application/json"),
                header("X-Quote", "it's"),
                header("Content-Length", "0"),
            ],
            None,
        );
        assert_eq!(
            curl_command(&record),
            "curl --http1.1 'http://example.com/path?q=a b' -H 'Accept: application/json' -H 'X-Quote: it'\\''s' -H 'Content-Length: 0' -H 'User-Agent:'"
        );
    }

    #[test]
    fn suppresses_curl_defaults_and_embeds_small_text_bodies() {
        let text = record("POST", Vec::new(), Some(b"hello world"));
        assert_eq!(
            curl_command(&text),
            "curl --http1.1 -X POST 'http://example.com/path?q=a b' -H 'User-Agent:' -H 'Accept:' -H 'Content-Type:' -H 'Expect:' --data-raw 'hello world'"
        );
    }

    #[test]
    fn keeps_existing_default_header_values() {
        let record = record(
            "POST",
            vec![
                header("User-Agent", "reqlog-test"),
                header("Accept", "*/*"),
                header("Content-Type", "text/plain"),
                header("Expect", "100-continue"),
            ],
            Some(b"hi"),
        );
        let command = curl_command(&record);
        assert!(command.contains("-H 'User-Agent: reqlog-test'"));
        assert!(command.contains("-H 'Accept: */*'"));
        assert!(command.contains("-H 'Content-Type: text/plain'"));
        assert!(command.contains("-H 'Expect: 100-continue'"));
        assert!(!command.contains("-H 'User-Agent:'"));
        assert!(!command.contains("-H 'Accept:'"));
        assert!(!command.contains("-H 'Content-Type:'"));
        assert!(!command.contains("-H 'Expect:'"));
    }

    #[test]
    fn uses_pipeline_for_binary_bodies() {
        let binary = record("POST", Vec::new(), Some(&[0, 1, 2]));
        assert_eq!(
            curl_command(&binary),
            "printf '%s' 'AAEC' | base64 -d | curl --http1.1 -X POST 'http://example.com/path?q=a b' -H 'User-Agent:' -H 'Accept:' -H 'Content-Type:' -H 'Expect:' --data-binary @-"
        );
    }

    #[test]
    fn skips_hop_by_hop_headers() {
        let record = record(
            "GET",
            vec![
                header("Transfer-Encoding", "chunked"),
                header("Proxy-Connection", "keep-alive"),
                header("Proxy-Authorization", "Basic abc"),
                header("Keep-Alive", "timeout=5"),
                header("TE", "trailers"),
                header("Trailer", "Expires"),
                header("X-Keep", "yes"),
                header("Accept", "*/*"),
            ],
            None,
        );
        let command = curl_command(&record);
        assert!(command.contains("-H 'X-Keep: yes'"));
        assert!(command.contains("-H 'Accept: */*'"));
        for skipped in [
            "Transfer-Encoding",
            "Proxy-Connection",
            "Proxy-Authorization",
            "Keep-Alive",
            "TE",
            "Trailer",
        ] {
            assert!(!command.contains(skipped), "{skipped} should be skipped");
        }
    }

    #[test]
    fn skips_connection_and_headers_named_in_it() {
        let record = record(
            "GET",
            vec![
                header("Connection", "keep-alive, X-Hop, Upgrade"),
                header("X-Hop", "drop-me"),
                header("Upgrade", "websocket"),
                header("Proxy-Authenticate", "Basic realm=test"),
                header("X-Keep", "yes"),
                header("Accept", "*/*"),
            ],
            None,
        );
        let command = curl_command(&record);
        assert!(command.contains("-H 'X-Keep: yes'"));
        assert!(command.contains("-H 'Accept: */*'"));
        for skipped in [
            "Connection",
            "X-Hop",
            "drop-me",
            "Upgrade",
            "Proxy-Authenticate",
        ] {
            assert!(!command.contains(skipped), "{skipped} should be skipped");
        }
    }

    #[test]
    fn websocket_records_keep_upgrade_handshake_headers() {
        let mut record = record(
            "GET",
            vec![
                header("Connection", "Upgrade"),
                header("Upgrade", "websocket"),
                header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ],
            None,
        );
        record.connection_type = ConnectionType::WebSocket;

        let command = curl_command(&record);

        assert!(command.contains("-H 'Connection: Upgrade'"));
        assert!(command.contains("-H 'Upgrade: websocket'"));
        assert!(command.contains("-H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ=='"));
    }

    #[test]
    fn uses_head_flag_get_body_method_and_http_version_flags() {
        let head = record("HEAD", Vec::new(), None);
        assert_eq!(
            curl_command(&head),
            "curl --http1.1 -I 'http://example.com/path?q=a b' -H 'User-Agent:' -H 'Accept:'"
        );

        let get_with_body = record("GET", Vec::new(), Some(b"payload"));
        assert!(
            curl_command(&get_with_body)
                .starts_with("curl --http1.1 -X GET 'http://example.com/path?q=a b'")
        );

        let mut http2 = record("GET", Vec::new(), None);
        http2.http_version = "HTTP/2".to_owned();
        assert!(curl_command(&http2).starts_with("curl --http2 'http://example.com"));
        http2.http_version = "HTTP/3".to_owned();
        assert!(curl_command(&http2).starts_with("curl --http3 'http://example.com"));
        http2.http_version = "HTTP/1.0".to_owned();
        assert!(curl_command(&http2).starts_with("curl --http1.0 'http://example.com"));
    }

    #[test]
    fn marks_truncated_bodies() {
        let mut record = record("POST", Vec::new(), Some(b"hello"));
        record.request.body = Some(Body {
            data_base64: "aGVsbG8=".to_owned(),
            captured_bytes: 5,
            total_bytes: Some(100),
            truncated: true,
        });
        assert!(curl_command(&record).ends_with(
            "--data-raw 'hello'\n# note: request body was truncated in the captured record (5 of 100 bytes captured)"
        ));
    }

    #[test]
    fn uses_upstream_url_and_rewrites_host_header() {
        let mut record = record("GET", vec![header("Host", "client.example")], None);
        record.client_request_url = "http://client.example/hello?x=1".to_owned();
        record.upstream_url = Some("http://127.0.0.1:9000/hello?x=1".to_owned());
        record.host_rewrite = Some(HostRewrite {
            client_host: "client.example".to_owned(),
            upstream_host: "127.0.0.1:9000".to_owned(),
        });

        let command = curl_command(&record);

        assert!(command.contains("'http://127.0.0.1:9000/hello?x=1'"));
        assert!(command.contains("-H 'Host: 127.0.0.1:9000'"));
        assert!(!command.contains("Host: client.example"));
    }

    #[test]
    fn notes_bodies_that_cannot_be_decoded() {
        let mut record = record("POST", Vec::new(), Some(b"hello"));
        record.request.body = Some(Body {
            data_base64: "!!!".to_owned(),
            captured_bytes: 5,
            total_bytes: Some(5),
            truncated: false,
        });
        let command = curl_command(&record);
        assert!(!command.contains("--data-binary"));
        assert!(command.contains("\n# note: request body could not be decoded: "));
    }

    #[test]
    fn head_with_body_uses_head_flag_and_notes_omission() {
        let record = record("HEAD", Vec::new(), Some(b"hello"));
        let command = curl_command(&record);
        assert!(command.starts_with("curl --http1.1 -I 'http://example.com/path?q=a b'"));
        assert!(!command.contains("--data-binary"));
        assert!(command.ends_with(
            "\n# note: curl -I cannot send a HEAD request body; the captured body was omitted"
        ));
    }

    #[test]
    fn bodies_with_carriage_returns_use_base64_pipeline() {
        let body = b"a\r\nb";
        let record = record("POST", Vec::new(), Some(body));
        let command = curl_command(&record);
        let encoded = base64::engine::general_purpose::STANDARD.encode(body);
        assert!(command.starts_with(&format!("printf '%s' '{encoded}' | base64 -d | curl")));
        assert!(command.contains("--data-binary @-"));
        assert!(!command.contains('\r'));
    }

    #[test]
    fn quotes_unsafe_request_method_tokens() {
        let mut record = record("POST", Vec::new(), None);
        record.request.method = "FOO'BAR".to_owned();
        assert!(curl_command(&record).contains("-X 'FOO'\\''BAR'"));
    }

    #[test]
    fn bodies_starting_with_at_use_data_raw() {
        let record = record("POST", Vec::new(), Some(b"@file"));
        let command = curl_command(&record);
        assert!(command.contains("--data-raw '@file'"));
        assert!(!command.contains("--data-binary '@file'"));
    }

    #[test]
    fn preserves_zero_content_length_when_no_body_is_sent() {
        let mut record = record("POST", vec![header("Content-Length", "0")], None);
        assert!(curl_command(&record).contains("-H 'Content-Length: 0'"));

        record.request.body = Some(Body {
            data_base64: "eA==".to_owned(),
            captured_bytes: 1,
            total_bytes: Some(1),
            truncated: false,
        });
        record.request.headers[0].value = "1".to_owned();
        let command = curl_command(&record);
        assert!(!command.contains("Content-Length"));
    }

    #[test]
    fn notes_request_bodies_that_are_still_streaming() {
        let mut record = record("POST", Vec::new(), Some(b"partial"));
        record.timing.request_sent_ms = None;
        let command = curl_command(&record);
        assert!(command.ends_with(
            "\n# note: request body may still be in progress; the captured body could be incomplete"
        ));
    }

    #[test]
    fn large_bodies_use_base64_heredoc_to_avoid_argument_limits() {
        let body = vec![b'x'; CURL_INLINE_BODY_BYTES + 1];
        let record = record("POST", Vec::new(), Some(&body));
        let command = curl_command(&record);
        assert!(command.starts_with(
            "base64 -d <<'REQLOG_BODY' | curl --http1.1 -X POST 'http://example.com/path?q=a b' -H 'User-Agent:' -H 'Accept:' -H 'Content-Type:' -H 'Expect:' --data-binary @-\n"
        ));
        assert!(command.ends_with("\nREQLOG_BODY"));
        assert!(!command.contains(&"x".repeat(CURL_INLINE_BODY_BYTES)));
        let body_lines = command.lines().skip(1).collect::<Vec<_>>();
        assert!(body_lines.iter().all(|line| line.len() <= 76));
        assert_eq!(body_lines.last().copied(), Some("REQLOG_BODY"));
    }
}
