use crate::record::RecordSummary;

#[derive(Debug, Clone, Default)]
pub(crate) struct Filter {
    conditions: Vec<Condition>,
}

#[derive(Debug, Clone)]
enum Condition {
    Method(String),
    Status(StatusMatch),
    Host(String),
    Url(String),
    Impossible,
}

#[derive(Debug, Clone, Copy)]
enum StatusMatch {
    Exact(u16),
    Class(u16),
}

impl Filter {
    /// 解析空白分隔的过滤条件，支持 `method:`、`status:`、`host:` 和 `url:` 前缀，裸词按 URL 子串匹配。
    pub(crate) fn parse(input: &str) -> Self {
        let mut conditions = Vec::new();
        for token in input.split_whitespace() {
            let (name, value) = match token.split_once(':') {
                Some((name, value)) => (name.to_ascii_lowercase(), value),
                None => ("url".to_owned(), token),
            };
            let condition = match name.as_str() {
                "method" => {
                    if value.is_empty() {
                        Condition::Impossible
                    } else {
                        Condition::Method(value.to_ascii_uppercase())
                    }
                }
                "status" => match StatusMatch::parse(value) {
                    Some(status) => Condition::Status(status),
                    None => Condition::Impossible,
                },
                "host" => {
                    if value.is_empty() {
                        Condition::Impossible
                    } else {
                        Condition::Host(value.to_ascii_lowercase())
                    }
                }
                "url" => Condition::Url(value.to_ascii_lowercase()),
                _ => Condition::Url(token.to_ascii_lowercase()),
            };
            conditions.push(condition);
        }
        Self { conditions }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.conditions.is_empty()
    }

    pub(crate) fn matches(&self, summary: &RecordSummary) -> bool {
        self.conditions.iter().all(|condition| match condition {
            Condition::Method(method) => summary.method.eq_ignore_ascii_case(method),
            Condition::Status(status) => summary.status.is_some_and(|code| status.matches(code)),
            Condition::Host(host) => summary.host.eq_ignore_ascii_case(host),
            Condition::Url(text) => summary.url.to_ascii_lowercase().contains(text),
            Condition::Impossible => false,
        })
    }
}

impl StatusMatch {
    /// 解析状态过滤值，支持精确状态码和 `2xx` 形式的类别匹配，非法值返回 `None`。
    fn parse(value: &str) -> Option<Self> {
        let value = value.to_ascii_lowercase();
        if let Ok(code) = value.parse::<u16>() {
            return Some(Self::Exact(code));
        }
        let bytes = value.as_bytes();
        if bytes.len() == 3
            && bytes[1] == b'x'
            && bytes[2] == b'x'
            && (b'1'..=b'5').contains(&bytes[0])
        {
            return Some(Self::Class(u16::from(bytes[0] - b'0')));
        }
        None
    }

    fn matches(self, code: u16) -> bool {
        match self {
            Self::Exact(expected) => code == expected,
            Self::Class(class) => code / 100 == class,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{
        ConnectionType, Direction, Record, RecordState, RequestData, ResponseData, Timing,
    };

    fn record(method: &str, url: &str, status: Option<u16>) -> RecordSummary {
        Record {
            id: "id".to_owned(),
            started_at: "2026-12-16T12:00:00Z".to_owned(),
            http_version: "HTTP/1.1".to_owned(),
            client_addr: "127.0.0.1:1".to_owned(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Http,
            client_request_url: url.to_owned(),
            upstream_url: None,
            host_rewrite: None,
            state: if status.is_some() {
                RecordState::Completed
            } else {
                RecordState::Pending
            },
            timing: Timing {
                request_sent_ms: None,
                response_headers_ms: None,
                completed_ms: None,
            },
            connection: None,
            request: RequestData {
                method: method.to_owned(),
                headers: Vec::new(),
                body: None,
            },
            response: status.map(|status_code| ResponseData {
                status_code,
                headers: Vec::new(),
                body: None,
            }),
            error: None,
            websocket: None,
        }
        .summary()
    }

    #[test]
    fn filters_are_case_insensitive_and_anded() {
        let filter = Filter::parse("method:get host:EXAMPLE.com status:2xx url:Path");
        let summary = record("GET", "http://example.com/Path?q=1", Some(204));

        assert!(filter.matches(&summary));
        assert!(!Filter::parse("method:post").matches(&summary));
    }

    #[test]
    fn bare_words_match_the_url_and_pending_has_no_status() {
        let summary = record("GET", "http://example.com/path", None);

        assert!(Filter::parse("path").matches(&summary));
        assert!(!Filter::parse("status:2xx").matches(&summary));
    }
}
