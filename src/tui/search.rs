use crate::record::{Body, Header, Record};

use super::body_view as body;

/// 返回 `record` 的可见字段或正文中是否包含 `query`。
pub(crate) fn record_matches(record: &Record, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let contains = |text: &str| contains_ci(text, &query);

    if contains(&record.id)
        || contains(&record.request.method)
        || contains(&record.client_request_url)
        || record.upstream_url.as_deref().is_some_and(&contains)
        || contains(&record.http_version)
        || contains(&record.client_addr)
        || contains(&record.state.to_string())
        || contains(&record.direction.to_string())
        || contains(&record.connection_type.to_string())
    {
        return true;
    }
    if record.response.as_ref().is_some_and(|response| {
        contains(&response.status_code.to_string())
            || headers_match(&response.headers, &query)
            || body_matches(response.body.as_ref(), &response.headers, &query)
    }) {
        return true;
    }
    if headers_match(&record.request.headers, &query)
        || body_matches(
            record.request.body.as_ref(),
            &record.request.headers,
            &query,
        )
    {
        return true;
    }
    if record.websocket.as_ref().is_some_and(|websocket| {
        websocket.messages.iter().any(|message| {
            contains(&message.direction.to_string())
                || contains(&message.kind.to_string())
                || message
                    .close_code
                    .is_some_and(|code| contains(&code.to_string()))
                || message
                    .payload
                    .decoded_bytes()
                    .ok()
                    .is_some_and(|bytes| contains(&String::from_utf8_lossy(&bytes)))
        })
    }) {
        return true;
    }
    record
        .error
        .as_ref()
        .is_some_and(|error| contains(&error.message))
}

fn contains_ci(text: &str, query: &str) -> bool {
    text.to_lowercase().contains(query)
}

fn headers_match(headers: &[Header], query: &str) -> bool {
    headers.iter().any(|header| {
        header.name.to_lowercase().contains(query) || header.value.to_lowercase().contains(query)
    })
}

fn body_matches(body: Option<&Body>, headers: &[Header], query: &str) -> bool {
    let Some(body) = body else {
        return false;
    };
    match body::render(body, headers) {
        Ok(rendered) => rendered.content.to_lowercase().contains(query),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        let body = Body {
            data_base64: "eyJ0b2tlbiI6ICJzZWNyZXQifQ==".to_owned(),
            captured_bytes: 19,
            total_bytes: Some(19),
            truncated: false,
        };
        Record {
            id: "record-1".to_owned(),
            started_at: "2026-01-01T00:00:00Z".to_owned(),
            http_version: "HTTP/1.1".to_owned(),
            client_addr: "127.0.0.1:1".to_owned(),
            direction: crate::record::Direction::Forward,
            connection_type: crate::record::ConnectionType::Http,
            client_request_url: "http://example.com/path?q=value".to_owned(),
            upstream_url: None,
            host_rewrite: None,
            state: crate::record::RecordState::Completed,
            timing: crate::record::Timing {
                request_sent_ms: None,
                response_headers_ms: None,
                completed_ms: None,
            },
            connection: None,
            request: crate::record::RequestData {
                method: "GET".to_owned(),
                headers: vec![Header {
                    name: "X-Trace".to_owned(),
                    value: "abc-123".to_owned(),
                }],
                body: None,
            },
            response: Some(crate::record::ResponseData {
                status_code: 200,
                headers: vec![Header {
                    name: "Content-Type".to_owned(),
                    value: "application/json".to_owned(),
                }],
                body: Some(body),
            }),
            error: None,
            websocket: None,
        }
    }

    #[test]
    fn matches_url_headers_status_and_decoded_body() {
        let record = record();
        assert!(record_matches(&record, "EXAMPLE.COM"));
        assert!(record_matches(&record, "x-trace"));
        assert!(record_matches(&record, "abc-123"));
        assert!(record_matches(&record, "200"));
        assert!(record_matches(&record, "secret"));
        assert!(!record_matches(&record, "missing"));
    }

    #[test]
    fn matches_websocket_message_payload_and_direction() {
        let mut record = record();
        record.websocket = Some(crate::record::WebSocketData {
            messages: vec![crate::record::WebSocketMessage {
                elapsed_ms: 1,
                direction: crate::record::WebSocketDirection::ClientToServer,
                kind: crate::record::WebSocketMessageKind::Text,
                payload: crate::record::Body {
                    data_base64: "bmVlZGxl".to_owned(),
                    captured_bytes: 6,
                    total_bytes: Some(6),
                    truncated: false,
                },
                close_code: None,
            }],
            truncated: false,
        });

        assert!(record_matches(&record, "needle"));
        assert!(record_matches(&record, "client → server"));
        assert!(record_matches(&record, "text"));
    }
}
