use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use regex::{Regex, RegexBuilder};

use crate::config::limits::{FILTER_MATCH_CACHE_LIMIT, SEARCH_TEXT_CACHE_BYTES};
use crate::record::{Body, Header, Record};
use crate::session::LiveSession;

use super::body_view as body;
use super::filter::Filter;
use super::text_search::{contains_ascii_case_insensitive, find_ascii_case_insensitive};

struct SearchableTextCache {
    revision: u64,
    text: Arc<str>,
    bytes: usize,
    last_query: Option<Arc<str>>,
    last_matched: bool,
}

struct FilterMatchCache {
    revision: u64,
    filter: Arc<str>,
    matched: bool,
}

/// 记录搜索文本与过滤条件的匹配缓存，按记录修订号失效并在内存预算内淘汰。
#[derive(Default)]
pub(crate) struct RecordMatchCache {
    search_text: HashMap<String, SearchableTextCache>,
    search_order: VecDeque<String>,
    search_bytes: usize,
    filter: HashMap<String, FilterMatchCache>,
}

impl RecordMatchCache {
    /// 清空所有缓存（会话清空时调用）。
    pub(crate) fn clear(&mut self) {
        self.search_text.clear();
        self.search_order.clear();
        self.search_bytes = 0;
        self.filter.clear();
    }

    /// 判断记录是否匹配当前搜索查询；可搜索文本与匹配结果都会缓存。
    pub(crate) fn search_match(
        &mut self,
        id: &str,
        revision: u64,
        query: &SearchQuery,
        session: &Arc<LiveSession>,
    ) -> bool {
        let fresh = self
            .search_text
            .get(id)
            .is_some_and(|cache| cache.revision == revision);
        if !fresh {
            let Some(record) = session.record(id) else {
                return false;
            };
            let text: Arc<str> = Arc::from(searchable_text(&record));
            if text.len() > SEARCH_TEXT_CACHE_BYTES {
                return query.matches_text(&text);
            }
            self.store_searchable_text(id, revision, text);
        }
        let Some(cache) = self.search_text.get_mut(id) else {
            return false;
        };
        if cache.last_query.as_ref() != Some(query.cache_key()) {
            cache.last_matched = query.matches_text(&cache.text);
            cache.last_query = Some(Arc::clone(query.cache_key()));
        }
        cache.last_matched
    }

    /// 判断记录是否匹配过滤条件；命中结果按记录修订号和过滤表达式缓存。
    pub(crate) fn filter_match(
        &mut self,
        id: &str,
        revision: u64,
        filter: &Filter,
        filter_key: &Arc<str>,
        session: &Arc<LiveSession>,
    ) -> bool {
        if let Some(entry) = self.filter.get(id)
            && entry.revision == revision
            && entry.filter.as_ref() == filter_key.as_ref()
        {
            return entry.matched;
        }
        let matched = session
            .record(id)
            .is_some_and(|record| filter.matches_record(&record));
        if self.filter.len() > FILTER_MATCH_CACHE_LIMIT {
            self.filter
                .retain(|id, _| session.record_revision(id).is_some());
        }
        self.filter.insert(
            id.to_owned(),
            FilterMatchCache {
                revision,
                filter: Arc::clone(filter_key),
                matched,
            },
        );
        matched
    }

    fn store_searchable_text(&mut self, id: &str, revision: u64, text: Arc<str>) {
        let bytes = text.len();
        let previous = self.search_text.insert(
            id.to_owned(),
            SearchableTextCache {
                revision,
                text,
                bytes,
                last_query: None,
                last_matched: false,
            },
        );
        if let Some(previous) = previous {
            self.search_bytes = self.search_bytes.saturating_sub(previous.bytes);
        } else {
            self.search_order.push_back(id.to_owned());
        }
        self.search_bytes = self.search_bytes.saturating_add(bytes);
        while self.search_bytes > SEARCH_TEXT_CACHE_BYTES {
            let Some(oldest) = self.search_order.pop_front() else {
                break;
            };
            if let Some(removed) = self.search_text.remove(&oldest) {
                self.search_bytes = self.search_bytes.saturating_sub(removed.bytes);
            }
        }
    }

    /// 返回当前缓存的搜索文本条目数。
    #[cfg(test)]
    pub(crate) fn search_entry_count(&self) -> usize {
        self.search_text.len()
    }

    /// 返回当前缓存的搜索文本总字节数。
    #[cfg(test)]
    pub(crate) fn search_cached_bytes(&self) -> usize {
        self.search_bytes
    }
}

/// 搜索选项：大小写敏感与正则模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct SearchOptions {
    /// 是否区分大小写。
    pub(crate) case_sensitive: bool,
    /// 是否按正则表达式匹配。
    pub(crate) regex: bool,
}

#[derive(Clone)]
enum SearchKind {
    CaseSensitiveLiteral {
        needle: String,
    },
    InsensitiveLiteral {
        lower: String,
        ascii: bool,
        regex: Regex,
    },
    Regex(Regex),
}

/// 预处理的搜索词，避免对每条记录重复归一化查询文本。
#[derive(Clone)]
pub(crate) struct SearchQuery {
    kind: SearchKind,
    cache_key: Arc<str>,
}

impl SearchQuery {
    /// 按给定选项编译搜索词；空白查询返回 `Ok(None)`，无效正则返回错误说明。
    pub(crate) fn compile(query: &str, options: SearchOptions) -> Result<Option<Self>, String> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(None);
        }
        let cache_key: Arc<str> = Arc::from(format!(
            "{}:{}:{}",
            if options.case_sensitive { 'C' } else { 'c' },
            if options.regex { 'R' } else { 'r' },
            query
        ));
        let kind = if options.regex {
            SearchKind::Regex(compile_regex(query, !options.case_sensitive)?)
        } else if options.case_sensitive {
            SearchKind::CaseSensitiveLiteral {
                needle: query.to_owned(),
            }
        } else {
            let ascii = query.is_ascii();
            let lower = if ascii {
                query.to_ascii_lowercase()
            } else {
                query.to_lowercase()
            };
            SearchKind::InsensitiveLiteral {
                lower,
                ascii,
                regex: compile_regex(&regex::escape(query), true)?,
            }
        };
        Ok(Some(Self { kind, cache_key }))
    }

    /// 使用默认选项（不区分大小写的字面量）编译查询，供测试使用。
    #[cfg(test)]
    pub(crate) fn new(query: &str) -> Option<Self> {
        Self::compile(query, SearchOptions::default())
            .ok()
            .flatten()
    }

    /// 返回用于缓存匹配结果的查询键，包含搜索选项。
    pub(crate) fn cache_key(&self) -> &Arc<str> {
        &self.cache_key
    }

    fn contains(&self, text: &str) -> bool {
        match &self.kind {
            SearchKind::CaseSensitiveLiteral { needle } => text.contains(needle.as_str()),
            SearchKind::InsensitiveLiteral {
                lower,
                ascii,
                regex,
            } => {
                if *ascii && text.is_ascii() {
                    contains_ascii_case_insensitive(text, lower)
                } else {
                    regex.is_match(text)
                }
            }
            SearchKind::Regex(regex) => regex.is_match(text),
        }
    }

    /// 返回文本中所有非重叠匹配的字节区间，供详情和列表高亮使用。
    pub(crate) fn find_ranges(&self, text: &str) -> Vec<(usize, usize)> {
        match &self.kind {
            SearchKind::CaseSensitiveLiteral { needle } => {
                if needle.is_empty() {
                    return Vec::new();
                }
                text.match_indices(needle.as_str())
                    .map(|(start, matched)| (start, start + matched.len()))
                    .collect()
            }
            SearchKind::InsensitiveLiteral {
                lower,
                ascii,
                regex,
            } => {
                if *ascii && text.is_ascii() {
                    let mut ranges = Vec::new();
                    let mut from = 0;
                    let needle_len = lower.len();
                    while let Some(start) = find_ascii_case_insensitive(text, lower, from) {
                        let end = start + needle_len;
                        ranges.push((start, end));
                        from = end;
                    }
                    ranges
                } else {
                    regex_ranges(regex, text)
                }
            }
            SearchKind::Regex(regex) => regex_ranges(regex, text),
        }
    }

    /// 判断单行或单个字段文本是否匹配当前查询，不分配匹配区间列表。
    pub(crate) fn is_match(&self, text: &str) -> bool {
        self.contains(text)
    }

    /// 判断由 [`searchable_text`] 构建的缓存文本是否包含当前搜索词。
    ///
    /// 正则模式按 NUL 分隔的字段逐个匹配，使 `^`/`$` 作用于单个字段而非整段拼接文本。
    pub(crate) fn matches_text(&self, text: &str) -> bool {
        match &self.kind {
            SearchKind::Regex(regex) => text
                .split_terminator('\0')
                .any(|field| regex.is_match(field)),
            _ => self.contains(text),
        }
    }

    /// 返回记录的可见字段或正文中是否包含当前搜索词。
    #[cfg(test)]
    pub(crate) fn matches(&self, record: &Record) -> bool {
        let contains = |text: &str| self.contains(text);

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
                || headers_match(&response.headers, self)
                || body_matches(response.body.as_ref(), &response.headers, self)
        }) {
            return true;
        }
        if headers_match(&record.request.headers, self)
            || body_matches(record.request.body.as_ref(), &record.request.headers, self)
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
}

/// 返回 `record` 的可见字段或正文中是否包含 `query`。
#[cfg(test)]
pub(crate) fn record_matches(record: &Record, query: &str) -> bool {
    SearchQuery::new(query).is_none_or(|query| query.matches(record))
}

fn compile_regex(pattern: &str, case_insensitive: bool) -> Result<Regex, String> {
    RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .build()
        .map_err(|error| format!("Invalid regex: {error}"))
}

fn regex_ranges(regex: &Regex, text: &str) -> Vec<(usize, usize)> {
    regex
        .find_iter(text)
        .filter(|matched| matched.end() > matched.start())
        .map(|matched| (matched.start(), matched.end()))
        .collect()
}

#[cfg(test)]
fn headers_match(headers: &[Header], query: &SearchQuery) -> bool {
    headers
        .iter()
        .any(|header| query.contains(&header.name) || query.contains(&header.value))
}

#[cfg(test)]
fn body_matches(body: Option<&Body>, headers: &[Header], query: &SearchQuery) -> bool {
    let Some(body) = body else {
        return false;
    };
    match body::render(body, headers) {
        Ok(rendered) => query.contains(&rendered.content),
        Err(_) => false,
    }
}

/// 将所有可搜索字段与解码后的正文拼接为以 NUL 分隔的文本，供列表搜索在多个查询词之间复用解码结果。
pub(crate) fn searchable_text(record: &Record) -> String {
    let mut text = String::new();
    push_field(&mut text, &record.id);
    push_field(&mut text, &record.request.method);
    push_field(&mut text, &record.client_request_url);
    if let Some(upstream_url) = &record.upstream_url {
        push_field(&mut text, upstream_url);
    }
    push_field(&mut text, &record.http_version);
    push_field(&mut text, &record.client_addr);
    push_field(&mut text, &record.state.to_string());
    push_field(&mut text, &record.direction.to_string());
    push_field(&mut text, &record.connection_type.to_string());
    if let Some(response) = &record.response {
        push_field(&mut text, &response.status_code.to_string());
        push_headers(&mut text, &response.headers);
        append_body(&mut text, response.body.as_ref(), &response.headers);
    }
    push_headers(&mut text, &record.request.headers);
    append_body(
        &mut text,
        record.request.body.as_ref(),
        &record.request.headers,
    );
    if let Some(websocket) = &record.websocket {
        for message in &websocket.messages {
            push_field(&mut text, &message.direction.to_string());
            push_field(&mut text, &message.kind.to_string());
            if let Some(code) = message.close_code {
                push_field(&mut text, &code.to_string());
            }
            if let Ok(bytes) = message.payload.decoded_bytes() {
                push_field(&mut text, &String::from_utf8_lossy(&bytes));
            }
        }
    }
    if let Some(error) = &record.error {
        push_field(&mut text, &error.message);
    }
    text
}

fn push_field(text: &mut String, field: &str) {
    text.push_str(field);
    text.push('\0');
}

fn push_headers(text: &mut String, headers: &[Header]) {
    for header in headers {
        push_field(text, &header.name);
        push_field(text, &header.value);
    }
}

fn append_body(text: &mut String, body: Option<&Body>, headers: &[Header]) {
    if let Some(body) = body
        && let Ok(rendered) = body::render(body, headers)
    {
        push_field(text, &rendered.content);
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

    #[test]
    fn unicode_queries_keep_case_folding() {
        let mut record = record();
        record.request.headers.push(Header {
            name: "X-Note".to_owned(),
            value: "CAFÉ".to_owned(),
        });
        assert!(record_matches(&record, "café"));
        assert!(record_matches(&record, "CAFÉ"));
        assert!(record_matches(&record, "caf"));
    }

    #[test]
    fn cached_searchable_text_matches_direct_search() {
        let record = record();
        let text = searchable_text(&record);
        for query in [
            "EXAMPLE.COM",
            "x-trace",
            "abc-123",
            "200",
            "secret",
            "missing",
            "content-type",
        ] {
            let compiled = SearchQuery::new(query).unwrap();
            assert_eq!(
                compiled.matches(&record),
                compiled.matches_text(&text),
                "query={query:?}"
            );
        }
    }

    #[test]
    fn search_options_support_case_sensitivity_and_regex() {
        let record = record();
        let case_sensitive = SearchQuery::compile(
            "SECRET",
            SearchOptions {
                case_sensitive: true,
                regex: false,
            },
        )
        .unwrap()
        .unwrap();
        assert!(!case_sensitive.matches(&record));

        let regex = SearchQuery::compile(
            "sec(ret|ond)",
            SearchOptions {
                case_sensitive: false,
                regex: true,
            },
        )
        .unwrap()
        .unwrap();
        assert!(regex.matches(&record));

        let anchored = SearchQuery::compile(
            "^record-1$",
            SearchOptions {
                case_sensitive: true,
                regex: true,
            },
        )
        .unwrap()
        .unwrap();
        assert!(anchored.matches(&record));
    }

    #[test]
    fn invalid_regex_reports_an_error() {
        let error = SearchQuery::compile(
            "(",
            SearchOptions {
                case_sensitive: false,
                regex: true,
            },
        )
        .err()
        .unwrap();
        assert!(error.contains("Invalid regex"));
    }

    #[test]
    fn find_ranges_supports_literal_case_and_regex() {
        let text = "Alpha alpha ALPHA";
        let insensitive = SearchQuery::new("alpha").unwrap();
        assert_eq!(insensitive.find_ranges(text).len(), 3);

        let sensitive = SearchQuery::compile(
            "alpha",
            SearchOptions {
                case_sensitive: true,
                regex: false,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(sensitive.find_ranges(text), vec![(6, 11)]);

        let regex = SearchQuery::compile(
            "a[a-z]+a",
            SearchOptions {
                case_sensitive: false,
                regex: true,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(regex.find_ranges(text).len(), 3);
    }

    #[test]
    fn cache_key_distinguishes_search_options() {
        let default = SearchQuery::compile("alpha", SearchOptions::default())
            .unwrap()
            .unwrap();
        let sensitive = SearchQuery::compile(
            "alpha",
            SearchOptions {
                case_sensitive: true,
                regex: false,
            },
        )
        .unwrap()
        .unwrap();
        let regex = SearchQuery::compile(
            "alpha",
            SearchOptions {
                case_sensitive: false,
                regex: true,
            },
        )
        .unwrap()
        .unwrap();
        assert_ne!(default.cache_key(), sensitive.cache_key());
        assert_ne!(default.cache_key(), regex.cache_key());
    }
}
