use crate::defs::ContentKind;
use crate::record::{Body, Header, Record, RecordState, RecordSummary};

use super::body_view as body;
use super::text_search::contains_ascii_case_insensitive;

/// 列表过滤条件集合；多个条件为 AND，每个条件支持 `!` 取反。
#[derive(Debug, Clone, Default)]
pub(crate) struct Filter {
    conditions: Vec<Condition>,
}

#[derive(Debug, Clone)]
struct Condition {
    negate: bool,
    kind: ConditionKind,
}

#[derive(Debug, Clone)]
enum ConditionKind {
    Method(String),
    Status(StatusMatch),
    Host(String),
    Url(String),
    Size(NumberMatch),
    Duration(NumberMatch),
    State(RecordState),
    Content(ContentKind),
    Header(String),
    Body(String),
    Impossible,
}

impl Condition {
    fn is_record_condition(&self) -> bool {
        matches!(self.kind, ConditionKind::Header(_) | ConditionKind::Body(_))
    }

    fn summary_matches(&self, summary: &RecordSummary) -> bool {
        if matches!(self.kind, ConditionKind::Impossible) {
            return false;
        }
        let result = match &self.kind {
            ConditionKind::Method(method) => summary.method.eq_ignore_ascii_case(method),
            ConditionKind::Status(status) => {
                summary.status.is_some_and(|code| status.matches(code))
            }
            ConditionKind::Host(host) => summary.host.eq_ignore_ascii_case(host),
            ConditionKind::Url(text) => contains_ascii_case_insensitive(&summary.url, text),
            ConditionKind::Size(size) => summary
                .response_size
                .is_some_and(|actual| size.matches(actual)),
            ConditionKind::Duration(duration) => summary
                .duration_ms
                .is_some_and(|actual| duration.matches(actual)),
            ConditionKind::State(state) => summary.state == *state,
            ConditionKind::Content(kind) => summary.content_kind == *kind,
            ConditionKind::Header(_) | ConditionKind::Body(_) => return true,
            ConditionKind::Impossible => false,
        };
        if self.negate { !result } else { result }
    }

    fn record_matches(&self, record: &Record) -> bool {
        let result = match &self.kind {
            ConditionKind::Header(text) => headers_match(record, text),
            ConditionKind::Body(text) => {
                body_matches(record.request.body.as_ref(), &record.request.headers, text)
                    || record.response.as_ref().is_some_and(|response| {
                        body_matches(response.body.as_ref(), &response.headers, text)
                    })
            }
            _ => return true,
        };
        if self.negate { !result } else { result }
    }
}

#[derive(Debug, Clone, Copy)]
enum StatusMatch {
    Exact(u16),
    Class(u16),
    Range(u16, u16),
}

#[derive(Debug, Clone, Copy)]
struct NumberMatch {
    operation: CompareOp,
    value: u64,
}

#[derive(Debug, Clone, Copy)]
enum CompareOp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
}

const SIZE_UNITS: &[(&str, u64)] = &[
    ("b", 1),
    ("k", 1024),
    ("kb", 1024),
    ("m", 1024 * 1024),
    ("mb", 1024 * 1024),
    ("g", 1024 * 1024 * 1024),
    ("gb", 1024 * 1024 * 1024),
];

const DURATION_UNITS: &[(&str, u64)] = &[("ms", 1), ("s", 1_000), ("m", 60_000)];

impl Filter {
    /// 解析空白分隔的过滤条件。
    ///
    /// 支持 `method:`、`status:`（状态码、`4xx` 或 `400-499` 范围）、`host:`、`url:`、
    /// `size:`（如 `>1mb`）、`duration:`（如 `>=500ms`）、`state:`、`content:`、`header:`、`body:`
    /// 和裸词；任意条件前加 `!` 表示取反，所有条件为 AND。
    /// `content:` 接受 `json`、`xml`、`doc`/`html`、`form`、`text`/`txt`、`bin`/`binary`、
    /// `ws`/`websocket`、`tun`/`tunnel`、`unknown`/`other`。
    pub(crate) fn parse(input: &str) -> Self {
        let mut conditions = Vec::new();
        for raw in input.split_whitespace() {
            let (negate, token) = match raw.strip_prefix('!') {
                Some(rest) => (true, rest),
                None => (false, raw),
            };
            let kind = parse_condition(token);
            conditions.push(Condition { negate, kind });
        }
        Self { conditions }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.conditions.is_empty()
    }

    /// 返回是否需要读取完整记录才能完成过滤（存在 `header:` 或 `body:` 条件）。
    pub(crate) fn needs_record(&self) -> bool {
        self.conditions.iter().any(Condition::is_record_condition)
    }

    /// 仅根据列表摘要判断过滤条件。
    pub(crate) fn matches(&self, summary: &RecordSummary) -> bool {
        self.conditions
            .iter()
            .filter(|condition| !condition.is_record_condition())
            .all(|condition| condition.summary_matches(summary))
    }

    /// 根据完整记录判断 `header:`/`body:` 条件。
    pub(crate) fn matches_record(&self, record: &Record) -> bool {
        self.conditions
            .iter()
            .filter(|condition| condition.is_record_condition())
            .all(|condition| condition.record_matches(record))
    }

    /// 同时根据摘要和完整记录判断所有条件。
    #[cfg(test)]
    pub(crate) fn matches_both(&self, summary: &RecordSummary, record: &Record) -> bool {
        self.matches(summary) && self.matches_record(record)
    }
}

fn parse_condition(token: &str) -> ConditionKind {
    if token.is_empty() {
        return ConditionKind::Impossible;
    }
    let (name, value) = match token.split_once(':') {
        Some((name, value)) => (name.to_ascii_lowercase(), value),
        None => ("url".to_owned(), token),
    };
    match name.as_str() {
        "method" => {
            if value.is_empty() {
                ConditionKind::Impossible
            } else {
                ConditionKind::Method(value.to_ascii_uppercase())
            }
        }
        "status" => {
            StatusMatch::parse(value).map_or(ConditionKind::Impossible, ConditionKind::Status)
        }
        "host" => {
            if value.is_empty() {
                ConditionKind::Impossible
            } else {
                ConditionKind::Host(value.to_ascii_lowercase())
            }
        }
        "url" => ConditionKind::Url(value.to_ascii_lowercase()),
        "size" => NumberMatch::parse(value, 1, SIZE_UNITS)
            .map_or(ConditionKind::Impossible, ConditionKind::Size),
        "duration" => NumberMatch::parse(value, 1, DURATION_UNITS)
            .map_or(ConditionKind::Impossible, ConditionKind::Duration),
        "state" => parse_state(value).map_or(ConditionKind::Impossible, ConditionKind::State),
        "content" => {
            ContentKind::parse(value).map_or(ConditionKind::Impossible, ConditionKind::Content)
        }
        "header" => {
            if value.is_empty() {
                ConditionKind::Impossible
            } else {
                ConditionKind::Header(value.to_ascii_lowercase())
            }
        }
        "body" => {
            if value.is_empty() {
                ConditionKind::Impossible
            } else {
                ConditionKind::Body(value.to_ascii_lowercase())
            }
        }
        _ => ConditionKind::Url(token.to_ascii_lowercase()),
    }
}

impl StatusMatch {
    /// 解析状态过滤值，支持精确状态码、`2xx` 类别和 `400-499` 范围，非法值返回 `None`。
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
        if let Some((start, end)) = value.split_once('-') {
            let start = start.parse::<u16>().ok()?;
            let end = end.parse::<u16>().ok()?;
            if start <= end {
                return Some(Self::Range(start, end));
            }
        }
        None
    }

    fn matches(self, code: u16) -> bool {
        match self {
            Self::Exact(expected) => code == expected,
            Self::Class(class) => code / 100 == class,
            Self::Range(start, end) => (start..=end).contains(&code),
        }
    }
}

impl NumberMatch {
    fn parse(value: &str, default_unit: u64, units: &[(&str, u64)]) -> Option<Self> {
        let value = value.trim().to_ascii_lowercase();
        let (operation, rest) = if let Some(rest) = value.strip_prefix(">=") {
            (CompareOp::Ge, rest)
        } else if let Some(rest) = value.strip_prefix("<=") {
            (CompareOp::Le, rest)
        } else if let Some(rest) = value.strip_prefix('>') {
            (CompareOp::Gt, rest)
        } else if let Some(rest) = value.strip_prefix('<') {
            (CompareOp::Lt, rest)
        } else if let Some(rest) = value.strip_prefix('=') {
            (CompareOp::Eq, rest)
        } else {
            (CompareOp::Eq, value.as_str())
        };
        let split = rest
            .find(|character: char| !character.is_ascii_digit())
            .unwrap_or(rest.len());
        if split == 0 {
            return None;
        }
        let number = rest[..split].parse::<u64>().ok()?;
        let suffix = &rest[split..];
        let multiplier = if suffix.is_empty() {
            default_unit
        } else {
            units
                .iter()
                .find(|(name, _)| *name == suffix)
                .map(|(_, multiplier)| *multiplier)?
        };
        Some(Self {
            operation,
            value: number.checked_mul(multiplier)?,
        })
    }

    fn matches(self, actual: u64) -> bool {
        match self.operation {
            CompareOp::Lt => actual < self.value,
            CompareOp::Le => actual <= self.value,
            CompareOp::Gt => actual > self.value,
            CompareOp::Ge => actual >= self.value,
            CompareOp::Eq => actual == self.value,
        }
    }
}

fn parse_state(value: &str) -> Option<RecordState> {
    match value.to_ascii_lowercase().as_str() {
        "completed" => Some(RecordState::Completed),
        "pending" => Some(RecordState::Pending),
        "error" => Some(RecordState::Error),
        _ => None,
    }
}

fn headers_match(record: &Record, needle: &str) -> bool {
    let request = record.request.headers.iter();
    let response = record
        .response
        .as_ref()
        .into_iter()
        .flat_map(|response| response.headers.iter());
    request.chain(response).any(|header| {
        contains_ascii_case_insensitive(&header.name, needle)
            || contains_ascii_case_insensitive(&header.value, needle)
    })
}

fn body_matches(body: Option<&Body>, headers: &[Header], needle: &str) -> bool {
    let Some(body) = body else {
        return false;
    };
    match body::render(body, headers) {
        Ok(rendered) => contains_ascii_case_insensitive(&rendered.content, needle),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use crate::record::{
        ConnectionType, Direction, Record, RecordState, RequestData, ResponseData, Timing,
    };

    use super::*;

    fn base_record(method: &str, url: &str, status: Option<u16>) -> Record {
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
                completed_ms: if status.is_some() { Some(2_000) } else { None },
            },
            connection: None,
            request: RequestData {
                method: method.to_owned(),
                headers: vec![Header {
                    name: "X-Trace".to_owned(),
                    value: "trace-42".to_owned(),
                }],
                body: None,
            },
            response: status.map(|status_code| ResponseData {
                status_code,
                headers: vec![Header {
                    name: "Content-Type".to_owned(),
                    value: "application/json".to_owned(),
                }],
                body: Some(Body {
                    data_base64: "eyJvayI6dHJ1ZX0=".to_owned(),
                    captured_bytes: 11,
                    total_bytes: Some(11),
                    truncated: false,
                }),
            }),
            error: None,
            websocket: None,
        }
    }

    fn summary(method: &str, url: &str, status: Option<u16>) -> RecordSummary {
        base_record(method, url, status).summary()
    }

    #[test]
    fn filters_are_case_insensitive_and_anded() {
        let filter = Filter::parse("method:get host:EXAMPLE.com status:2xx url:Path");
        let summary = summary("GET", "http://example.com/Path?q=1", Some(204));

        assert!(filter.matches(&summary));
        assert!(!Filter::parse("method:post").matches(&summary));
    }

    #[test]
    fn bare_words_match_the_url_and_pending_has_no_status() {
        let summary = summary("GET", "http://example.com/path", None);

        assert!(Filter::parse("path").matches(&summary));
        assert!(!Filter::parse("status:2xx").matches(&summary));
    }

    #[test]
    fn negation_ranges_size_duration_and_state() {
        let summary = summary("OPTIONS", "http://example.com/a", Some(404));

        assert!(Filter::parse("status:400-499").matches(&summary));
        assert!(Filter::parse("!method:GET").matches(&summary));
        assert!(!Filter::parse("!status:4xx").matches(&summary));
        assert!(Filter::parse("duration:>=1s").matches(&summary));
        assert!(Filter::parse("duration:>=2000ms").matches(&summary));
        assert!(!Filter::parse("duration:>2s").matches(&summary));
        assert!(Filter::parse("size:11b").matches(&summary));
        assert!(Filter::parse("state:completed").matches(&summary));
        assert!(!Filter::parse("state:pending").matches(&summary));
        assert!(!Filter::parse("state:unknown").matches(&summary));
        assert!(!Filter::parse("!state:unknown").matches(&summary));
    }

    #[test]
    fn content_condition_matches_content_kind_and_supports_aliases() {
        let json = summary("GET", "http://example.com/a", Some(200));
        assert!(Filter::parse("content:json").matches(&json));
        assert!(Filter::parse("content:JSON").matches(&json));
        assert!(Filter::parse("!content:xml").matches(&json));
        assert!(!Filter::parse("content:xml").matches(&json));
        assert!(!Filter::parse("content:bogus").matches(&json));
        assert!(!Filter::parse("!content:bogus").matches(&json));
        assert!(!Filter::parse("content:").matches(&json));

        let mut websocket = base_record("GET", "http://example.com/ws", Some(101));
        websocket.connection_type = ConnectionType::WebSocket;
        assert!(Filter::parse("content:ws").matches(&websocket.summary()));
        assert!(Filter::parse("content:websocket").matches(&websocket.summary()));

        let mut document = base_record("GET", "http://example.com/page", Some(200));
        document.response.as_mut().unwrap().headers[0].value =
            "text/html; charset=utf-8".to_owned();
        assert!(Filter::parse("content:doc").matches(&document.summary()));
        assert!(Filter::parse("content:html").matches(&document.summary()));

        let record = base_record("GET", "http://example.com/a", Some(200));
        assert!(Filter::parse("method:GET content:json").matches_both(&record.summary(), &record));
    }

    #[test]
    fn header_and_body_conditions_use_the_full_record() {
        let record = base_record("GET", "http://example.com/a", Some(200));
        let summary = record.summary();
        let filter = Filter::parse("header:x-trace !header:authorization body:ok");

        assert!(filter.needs_record());
        assert!(filter.matches_record(&record));
        assert!(filter.matches_both(&summary, &record));

        let unmatched = Filter::parse("body:missing");
        assert!(unmatched.needs_record());
        assert!(!unmatched.matches_both(&summary, &record));

        let negated = Filter::parse("!body:missing");
        assert!(negated.matches_both(&summary, &record));
    }
}
