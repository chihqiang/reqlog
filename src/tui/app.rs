use std::cmp::Ordering;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line;
use ratatui::widgets::TableState;

use super::curl;
use super::detail::{self, DetailPane, WebSocketFilter};
use super::detail_style;
use super::export::{self, ExportAction};
use super::guide::cycle_ip_guide_address;
use super::input::{
    delete_char_at, delete_char_before, delete_word_before, insert_at, insert_char_at,
};
use super::replay::ReplayService;
use super::resources::{ResourceMonitor, ResourceStats};
use super::search;
use super::search_state::{SearchInputAction, SearchState};
use super::stats;
use super::structured_state::StructuredState;
use crate::config::limits::{DETAIL_PANE_CACHE_BYTES, SLOW_REQUEST_MS};
use crate::config::{AccessMode, ProxyDirection};
use crate::proxy::ProxyActivity;
use crate::record::{ConnectionType, Record, RecordSummary};
use crate::session::{LiveSession, RuntimeMessages};
use crate::tui::filter::Filter;

struct CachedPane {
    fingerprint: u64,
    text: String,
}

struct DetailMatchCache {
    version: u64,
    search: String,
    options: search::SearchOptions,
    lines: Vec<usize>,
}

struct DetailStyledCache {
    version: u64,
    lines: Vec<Line<'static>>,
}

struct DetailWrapCache {
    version: u64,
    search: String,
    case_sensitive: bool,
    regex: bool,
    width: u16,
    wrap: bool,
    max_line_width: usize,
    wrapped: detail_style::WrappedDetail,
}

/// IP 模式引导页可切换的本机地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GuideAddress {
    /// 网卡名称，例如 `en0`。
    pub(crate) interface: String,
    /// 网卡 IPv4 地址。
    pub(crate) ip: IpAddr,
}

/// 生成引导页所需的原始监听地址，供切换网卡地址时重新渲染。
#[derive(Debug, Clone)]
pub(crate) struct GuideSource {
    pub(crate) proxy_addr: SocketAddr,
    pub(crate) socks_addr: Option<SocketAddr>,
    pub(crate) direction: ProxyDirection,
    pub(crate) ca_addr: Option<SocketAddr>,
    pub(crate) ca_error: Option<String>,
    pub(crate) http3_addr: Option<SocketAddr>,
    pub(crate) ca_fingerprint_sha256: String,
}

/// IP 模式接入引导页显示的数据。
pub(crate) struct GuideInfo {
    pub(crate) proxy_label: String,
    pub(crate) proxy_url: String,
    pub(crate) proxy_usage: String,
    pub(crate) proxy_env_command: Option<String>,
    pub(crate) socks_label: Option<String>,
    pub(crate) http3_url: Option<String>,
    pub(crate) ca_url: Option<String>,
    pub(crate) ca_fingerprint_sha256: String,
    pub(crate) qr_proxy_lines: Vec<String>,
    pub(crate) qr_ca_lines: Vec<String>,
    pub(crate) warnings: Vec<String>,
    pub(crate) ca_error: Option<String>,
    pub(crate) addresses: Vec<GuideAddress>,
    pub(crate) selected_address: usize,
    pub(crate) source: Option<GuideSource>,
}

/// 引导页当前显示的二维码目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum GuideQrTarget {
    /// CA 证书下载页 URL。
    #[default]
    Ca,
    /// 代理 URL。
    Proxy,
}

impl GuideQrTarget {
    pub(crate) const fn next(self) -> Self {
        match self {
            Self::Ca => Self::Proxy,
            Self::Proxy => Self::Ca,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    Guide,
    List,
    Detail,
}

/// 列表排序方式；默认按最新在前，其余按字段排序且缺失值排在最后。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ListSort {
    /// 默认顺序：最新记录在前。
    #[default]
    Newest,
    /// 按耗时降序（最慢在前）。
    DurationDesc,
    /// 按耗时升序（最快在前）。
    DurationAsc,
    /// 按状态码降序（5xx/4xx 等异常状态优先，无状态码记录最后）。
    StatusDesc,
    /// 按响应大小降序（最大在前，无响应大小记录最后）。
    SizeDesc,
    /// 按响应大小升序（最小在前，无响应大小记录最后）。
    SizeAsc,
}

impl ListSort {
    pub(crate) const fn next(self) -> Self {
        match self {
            Self::Newest => Self::DurationDesc,
            Self::DurationDesc => Self::DurationAsc,
            Self::DurationAsc => Self::StatusDesc,
            Self::StatusDesc => Self::SizeDesc,
            Self::SizeDesc => Self::SizeAsc,
            Self::SizeAsc => Self::Newest,
        }
    }

    pub(crate) const fn label(self) -> Option<&'static str> {
        match self {
            Self::Newest => None,
            Self::DurationDesc => Some("duration ↓"),
            Self::DurationAsc => Some("duration ↑"),
            Self::StatusDesc => Some("status ↓"),
            Self::SizeDesc => Some("size ↓"),
            Self::SizeAsc => Some("size ↑"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyAction {
    Continue,
    Quit,
    CopyCurl(String),
    CopyText { text: String, notice: String },
}

pub(crate) struct App {
    pub(crate) mode: AccessMode,
    pub(crate) listen_label: String,
    pub(crate) session: Arc<LiveSession>,
    pub(crate) messages: RuntimeMessages,
    pub(crate) view: View,
    pub(crate) filter_text: String,
    pub(crate) filter_cursor: usize,
    pub(crate) filter_editing: bool,
    pub(crate) search: SearchState,
    pub(crate) filter: Filter,
    pub(crate) rows: Vec<Arc<RecordSummary>>,
    rows_revision: u64,
    rows_filter_text: String,
    rows_search_text: String,
    rows_search_options: search::SearchOptions,
    list_highlight_query: Option<search::SearchQuery>,
    pub(crate) table_state: TableState,
    pub(crate) list_page_size: usize,
    pub(crate) list_sort: ListSort,
    follow_enabled: bool,
    match_cache: search::RecordMatchCache,
    pub(crate) detail_id: Option<String>,
    pub(crate) detail_pane: DetailPane,
    pub(crate) detail_scroll: usize,
    pub(crate) detail_wrap_enabled: bool,
    pub(crate) detail_hscroll: usize,
    pub(crate) detail_is_websocket: bool,
    pub(crate) ws_filter: WebSocketFilter,
    pub(crate) ws_selected: Option<usize>,
    ws_scroll_to_selected: bool,
    detail_revision: u64,
    detail_text_version: u64,
    detail_styled: Option<DetailStyledCache>,
    detail_wrap: Option<DetailWrapCache>,
    detail_matches: Option<DetailMatchCache>,
    detail_match_index: Option<usize>,
    detail_rendered_fingerprint: Option<u64>,
    detail_pane_cache: HashMap<DetailPane, CachedPane>,
    detail_pane_cache_bytes: usize,
    detail_viewport_width: usize,
    detail_viewport_height: usize,
    structured: StructuredState,
    pub(crate) show_help: bool,
    pub(crate) show_stats: bool,
    pub(crate) stats_scroll: usize,
    pub(crate) stats_page_size: usize,
    stats_cache: Option<(u64, stats::SessionStats)>,
    resources: ResourceMonitor,
    pub(crate) export_menu: Option<usize>,
    export_record_id: Option<String>,
    pub(crate) detail_text: String,
    pub(crate) detail_error: Option<String>,
    pub(crate) confirm_clear: bool,
    pub(crate) guide: Option<GuideInfo>,
    pub(crate) guide_qr_target: GuideQrTarget,
    guide_return_view: View,
    pub(crate) guide_scroll: usize,
    pub(crate) guide_page_size: usize,
    pub(crate) system_proxy_status: Option<String>,
    pub(crate) activity: ProxyActivity,
    replay: Option<ReplayService>,
}

impl App {
    /// 创建 TUI 应用状态。
    ///
    /// 提供引导信息时以引导页作为初始视图，否则进入列表页，并初始化过滤、搜索和详情缓存。
    pub(crate) fn new(
        mode: AccessMode,
        listen_label: String,
        session: Arc<LiveSession>,
        messages: RuntimeMessages,
        guide: Option<GuideInfo>,
        system_proxy_status: Option<String>,
    ) -> Self {
        let view = if guide.is_some() {
            View::Guide
        } else {
            View::List
        };
        let guide_qr_target = match guide.as_ref() {
            Some(info) if info.qr_ca_lines.is_empty() && !info.qr_proxy_lines.is_empty() => {
                GuideQrTarget::Proxy
            }
            _ => GuideQrTarget::Ca,
        };
        Self {
            mode,
            listen_label,
            session,
            messages,
            view,
            filter_text: String::new(),
            filter_cursor: 0,
            filter_editing: false,
            search: SearchState::default(),
            filter: Filter::default(),
            rows: Vec::new(),
            rows_revision: u64::MAX,
            rows_filter_text: String::new(),
            rows_search_text: String::new(),
            rows_search_options: search::SearchOptions::default(),
            list_highlight_query: None,
            table_state: TableState::default(),
            list_page_size: 10,
            list_sort: ListSort::Newest,
            follow_enabled: true,
            match_cache: search::RecordMatchCache::default(),
            detail_id: None,
            detail_pane: DetailPane::Overview,
            detail_scroll: 0,
            detail_wrap_enabled: true,
            detail_hscroll: 0,
            detail_is_websocket: false,
            ws_filter: WebSocketFilter::All,
            ws_selected: None,
            ws_scroll_to_selected: false,
            detail_revision: u64::MAX,
            detail_text_version: 0,
            detail_styled: None,
            detail_wrap: None,
            detail_matches: None,
            detail_match_index: None,
            detail_rendered_fingerprint: None,
            detail_pane_cache: HashMap::new(),
            detail_pane_cache_bytes: 0,
            detail_viewport_width: 0,
            detail_viewport_height: 0,
            structured: StructuredState::default(),
            show_help: false,
            show_stats: false,
            stats_scroll: 0,
            stats_page_size: 10,
            stats_cache: None,
            resources: ResourceMonitor::new(),
            export_menu: None,
            export_record_id: None,
            detail_text: String::new(),
            detail_error: None,
            confirm_clear: false,
            guide,
            guide_qr_target,
            guide_return_view: View::List,
            guide_scroll: 0,
            guide_page_size: 10,
            system_proxy_status,
            activity: ProxyActivity::default(),
            replay: None,
        }
    }

    /// 绑定当前代理会话的重放服务；离线加载会话不调用此方法。
    pub(crate) fn with_replay(mut self, replay: ReplayService) -> Self {
        self.replay = Some(replay);
        self
    }

    /// 绑定与代理监听器共享的客户端连通性统计。
    pub(crate) fn with_activity(mut self, activity: ProxyActivity) -> Self {
        self.activity = activity;
        self
    }

    /// 在会话修订号、过滤文本或搜索文本变化时重建列表。
    ///
    /// 记录默认按最新在前排列，可按耗时排序；过滤和搜索后调用 `restore_selection`
    /// 尽量保持原选中项与滚动位置。
    /// 列表仅在列表视图中重建；详情中的搜索只作用于当前详情，引导页也不显示列表，
    /// 因此列表推迟到进入列表后的首次绘制再重建。
    pub(crate) fn refresh(&mut self) {
        if self.view != View::List {
            return;
        }
        self.refresh_list();
    }

    /// 按当前过滤、搜索与排序重建列表行，不受当前视图限制。
    fn refresh_list(&mut self) {
        let revision = self.session.revision();
        let search_options = self.search.options();
        if revision == self.rows_revision
            && self.filter_text == self.rows_filter_text
            && self.search.text == self.rows_search_text
            && search_options == self.rows_search_options
        {
            return;
        }
        let selected_index = self.table_state.selected();
        let selected_id = selected_index
            .and_then(|index| self.rows.get(index))
            .map(|summary| summary.id.clone());
        let top_id = self
            .rows
            .get(self.table_state.offset())
            .map(|summary| summary.id.clone());
        let previous_offset = self.table_state.offset();
        let follow_latest = self.follow_enabled
            && self.list_sort == ListSort::Newest
            && previous_offset == 0
            && matches!(selected_index, None | Some(0));
        let filter = Filter::parse(&self.filter_text);
        self.filter = filter.clone();
        let summaries = self.session.shared_summaries_with_revisions();
        let mut rows = if filter.needs_record() {
            let filter_key: Arc<str> = Arc::from(self.filter_text.as_str());
            let session = Arc::clone(&self.session);
            let mut matched_rows = Vec::new();
            for (summary, revision) in summaries.into_iter().rev() {
                if !filter.matches(&summary) {
                    continue;
                }
                if self.match_cache.filter_match(
                    &summary.id,
                    revision,
                    &filter,
                    &filter_key,
                    &session,
                ) {
                    matched_rows.push((summary, revision));
                }
            }
            matched_rows
        } else {
            summaries
                .into_iter()
                .rev()
                .filter(|(summary, _)| filter.matches(summary))
                .collect::<Vec<_>>()
        };
        let search_text = self.search.text.trim().to_owned();
        let query = match search::SearchQuery::compile(&search_text, search_options) {
            Ok(query) => {
                self.search.error = None;
                query
            }
            Err(error) => {
                self.search.error = Some(error);
                None
            }
        };
        self.list_highlight_query = query.clone();
        if let Some(query) = query {
            let session = Arc::clone(&self.session);
            let mut matched_rows = Vec::with_capacity(rows.len());
            for (summary, revision) in rows {
                if self
                    .match_cache
                    .search_match(&summary.id, revision, &query, &session)
                {
                    matched_rows.push((summary, revision));
                }
            }
            rows = matched_rows;
        }
        match self.list_sort {
            ListSort::Newest => {}
            ListSort::DurationDesc => rows.sort_by(|(left, _), (right, _)| {
                compare_option(left.duration_ms, right.duration_ms, true)
            }),
            ListSort::DurationAsc => rows.sort_by(|(left, _), (right, _)| {
                compare_option(left.duration_ms, right.duration_ms, false)
            }),
            ListSort::StatusDesc => rows
                .sort_by(|(left, _), (right, _)| compare_option(left.status, right.status, true)),
            ListSort::SizeDesc => rows.sort_by(|(left, _), (right, _)| {
                compare_option(left.response_size, right.response_size, true)
            }),
            ListSort::SizeAsc => rows.sort_by(|(left, _), (right, _)| {
                compare_option(left.response_size, right.response_size, false)
            }),
        }
        self.rows = rows.into_iter().map(|(summary, _)| summary).collect();
        self.rows_revision = revision;
        self.rows_filter_text = self.filter_text.clone();
        self.rows_search_text = self.search.text.clone();
        self.rows_search_options = search_options;
        self.restore_selection(
            selected_id.as_deref(),
            top_id.as_deref(),
            previous_offset,
            follow_latest,
        );
    }

    /// 在详情视图中按记录修订号重新渲染当前记录的当前面板。
    ///
    /// 若记录或 ID 已不存在，则清空详情并返回列表视图。
    pub(crate) fn refresh_detail(&mut self) {
        if self.view != View::Detail {
            return;
        }
        let Some(revision) = self
            .detail_id
            .as_deref()
            .and_then(|id| self.session.record_revision(id))
        else {
            if self.detail_id.is_some() {
                self.detail_id = None;
                self.detail_text.clear();
                self.invalidate_detail_render();
                self.clear_detail_pane_cache();
            }
            self.view = View::List;
            return;
        };
        if revision == self.detail_revision {
            return;
        }
        let id = self
            .detail_id
            .as_deref()
            .expect("detail_id was checked above")
            .to_owned();
        let Some(record) = self.session.record(&id) else {
            self.detail_id = None;
            self.detail_text.clear();
            self.invalidate_detail_render();
            self.clear_detail_pane_cache();
            self.view = View::List;
            return;
        };
        let pane = self.detail_pane;
        self.detail_is_websocket = record.connection_type == ConnectionType::WebSocket;
        if let Some(selected) = self.ws_selected
            && record
                .websocket
                .as_ref()
                .is_none_or(|websocket| selected >= websocket.messages.len())
        {
            self.ws_selected = None;
        }
        let record_fingerprint = pane_fingerprint(&record, pane, self.ws_filter, self.ws_selected);
        let render_fingerprint = if pane == DetailPane::Structured {
            structured_render_fingerprint(record_fingerprint, self.structured.state_version())
        } else {
            record_fingerprint
        };
        if self.detail_error.is_none()
            && self.detail_rendered_fingerprint == Some(render_fingerprint)
        {
            self.detail_revision = revision;
            return;
        }
        if pane == DetailPane::Structured {
            self.refresh_structured_detail(&record, record_fingerprint, render_fingerprint);
            self.detail_revision = revision;
            return;
        }
        if let Some(cached) = self.detail_pane_cache.get(&pane)
            && cached.fingerprint == render_fingerprint
        {
            let cached_text = cached.text.clone();
            self.detail_text = cached_text;
            self.detail_error = None;
            self.invalidate_detail_render();
            self.detail_rendered_fingerprint = Some(render_fingerprint);
            self.detail_revision = revision;
            return;
        }
        let options = detail::DetailRenderOptions {
            websocket_filter: self.ws_filter,
            websocket_selected: self.ws_selected,
        };
        let mut bytes = Vec::new();
        match detail::write_pane_with_options(&mut bytes, &record, pane, options) {
            Ok(()) => {
                self.detail_text = String::from_utf8(bytes)
                    .unwrap_or_else(|error| format!("Unable to render record detail: {error}"));
                self.detail_error = None;
            }
            Err(error) => {
                self.detail_text.clear();
                self.detail_error = Some(error.to_string());
            }
        }
        self.invalidate_detail_render();
        if self.detail_error.is_none() {
            self.cache_detail_pane(pane, render_fingerprint);
            self.detail_rendered_fingerprint = Some(render_fingerprint);
        } else if let Some(previous) = self.detail_pane_cache.remove(&pane) {
            self.detail_pane_cache_bytes = self
                .detail_pane_cache_bytes
                .saturating_sub(previous.text.len());
        }
        self.detail_revision = revision;
    }

    fn refresh_structured_detail(
        &mut self,
        record: &Record,
        record_fingerprint: u64,
        render_fingerprint: u64,
    ) {
        match self.structured.render(record, record_fingerprint) {
            Ok(text) => {
                self.detail_text = text;
                self.detail_error = None;
                self.invalidate_detail_render();
                self.detail_rendered_fingerprint = Some(render_fingerprint);
            }
            Err(error) => {
                self.detail_text.clear();
                self.detail_error = Some(error.to_string());
                self.invalidate_detail_render();
            }
        }
    }

    fn cache_detail_pane(&mut self, pane: DetailPane, fingerprint: u64) {
        let bytes = self.detail_text.len();
        if bytes > DETAIL_PANE_CACHE_BYTES {
            return;
        }
        if let Some(previous) = self.detail_pane_cache.remove(&pane) {
            self.detail_pane_cache_bytes = self
                .detail_pane_cache_bytes
                .saturating_sub(previous.text.len());
        }
        if self.detail_pane_cache_bytes.saturating_add(bytes) > DETAIL_PANE_CACHE_BYTES {
            self.clear_detail_pane_cache();
        }
        self.detail_pane_cache.insert(
            pane,
            CachedPane {
                fingerprint,
                text: self.detail_text.clone(),
            },
        );
        self.detail_pane_cache_bytes = self.detail_pane_cache_bytes.saturating_add(bytes);
    }

    fn clear_detail_pane_cache(&mut self) {
        self.detail_pane_cache.clear();
        self.detail_pane_cache_bytes = 0;
    }

    /// 返回影响界面显示的数据修订号（会话记录、运行时消息与客户端连通性统计）。
    pub(crate) fn data_revision(&self) -> (u64, u64, u64) {
        (
            self.session.revision(),
            self.messages.revision(),
            self.activity.revision(),
        )
    }

    fn invalidate_detail_render(&mut self) {
        self.detail_text_version = self.detail_text_version.wrapping_add(1);
        self.detail_styled = None;
        self.detail_wrap = None;
        self.detail_matches = None;
        self.detail_match_index = None;
        self.detail_rendered_fingerprint = None;
    }

    /// 按当前详情文本、搜索词、宽度和换行模式更新样式与折行缓存，并把滚动位置限制在有效范围内。
    pub(crate) fn prepare_detail_render(&mut self, width: u16, height: u16) {
        self.detail_viewport_width = usize::from(width);
        self.detail_viewport_height = usize::from(height);
        let version = self.detail_text_version;
        let search_options = self.search.options();
        let styled_stale = !matches!(
            &self.detail_styled,
            Some(cache) if cache.version == version
        );
        if styled_stale {
            let lines = detail_style::styled_detail_lines_with_query(&self.detail_text, None);
            self.detail_styled = Some(DetailStyledCache { version, lines });
        }
        let wrap_stale = !matches!(
            &self.detail_wrap,
            Some(cache)
                if cache.version == version
                    && cache.search == self.search.text
                    && cache.case_sensitive == search_options.case_sensitive
                    && cache.regex == search_options.regex
                    && cache.width == width
                    && cache.wrap == self.detail_wrap_enabled
        );
        if wrap_stale {
            let search = self.search.text.clone();
            let query = if search.trim().is_empty() {
                self.search.error = None;
                None
            } else {
                match search::SearchQuery::compile(search.trim(), search_options) {
                    Ok(query) => {
                        self.search.error = None;
                        query
                    }
                    Err(error) => {
                        self.search.error = Some(error);
                        None
                    }
                }
            };
            let base_lines = self
                .detail_styled
                .as_ref()
                .map(|cache| cache.lines.as_slice())
                .unwrap_or_default();
            let wrapped = if self.detail_wrap_enabled {
                detail_style::wrap_highlighted_lines_with_query(
                    base_lines,
                    &self.detail_text,
                    query.as_ref(),
                    width,
                )
            } else {
                let lines = detail_style::highlight_styled_lines_with_query(
                    base_lines,
                    &self.detail_text,
                    query.as_ref(),
                );
                let logical_starts = (0..lines.len()).collect();
                detail_style::WrappedDetail {
                    lines,
                    logical_starts,
                }
            };
            let max_line_width = if self.detail_wrap_enabled {
                0
            } else {
                wrapped.lines.iter().map(Line::width).max().unwrap_or(0)
            };
            self.detail_wrap = Some(DetailWrapCache {
                version,
                search,
                case_sensitive: search_options.case_sensitive,
                regex: search_options.regex,
                width,
                wrap: self.detail_wrap_enabled,
                max_line_width,
                wrapped,
            });
        }
        if self.ws_scroll_to_selected {
            self.ws_scroll_to_selected = false;
            if let Some(line) = self
                .detail_text
                .lines()
                .position(|line| line.starts_with("> #"))
            {
                self.detail_scroll = self.logical_line_to_visual(line);
            }
        }
        if let Some(line) = self.structured.take_scroll_target() {
            let visual = self.logical_line_to_visual(line);
            let viewport = self.detail_viewport_height.max(1);
            if visual < self.detail_scroll {
                self.detail_scroll = visual;
            } else if visual >= self.detail_scroll.saturating_add(viewport) {
                self.detail_scroll = visual.saturating_sub(viewport.saturating_sub(1));
            }
        }
        let max_scroll = self
            .detail_wrap
            .as_ref()
            .map_or(0, |cache| cache.wrapped.lines.len())
            .saturating_sub(self.detail_viewport_height);
        if self.detail_scroll > max_scroll {
            self.detail_scroll = max_scroll;
        }
        let max_hscroll = self.detail_max_hscroll();
        if self.detail_hscroll > max_hscroll {
            self.detail_hscroll = max_hscroll;
        }
    }

    /// 返回当前滚动位置和视口高度对应的可见视觉行切片。
    pub(crate) fn visible_detail_lines(&self) -> &[Line<'static>] {
        let Some(cache) = &self.detail_wrap else {
            return &[];
        };
        let total = cache.wrapped.lines.len();
        let start = self.detail_scroll.min(total);
        let end = start.saturating_add(self.detail_viewport_height).min(total);
        &cache.wrapped.lines[start..end]
    }

    fn detail_wrap_cache(&self) -> Option<&detail_style::WrappedDetail> {
        let cache = self.detail_wrap.as_ref()?;
        // Line breaks only depend on text and width; search highlighting only splits spans,
        // so the cached layout stays valid while the search text is being edited.
        (cache.version == self.detail_text_version && cache.wrap == self.detail_wrap_enabled)
            .then_some(&cache.wrapped)
    }

    fn detail_max_scroll(&self) -> usize {
        if let Some(wrapped) = self.detail_wrap_cache() {
            return wrapped
                .lines
                .len()
                .saturating_sub(self.detail_viewport_height.max(1));
        }
        self.detail_text.lines().count().saturating_sub(1)
    }

    fn detail_page_step(&self) -> usize {
        if self.detail_wrap_cache().is_some() {
            self.detail_viewport_height.max(1)
        } else {
            10
        }
    }

    fn detail_max_hscroll(&self) -> usize {
        if self.detail_wrap_enabled {
            return 0;
        }
        let Some(cache) = &self.detail_wrap else {
            return 0;
        };
        if cache.wrap != self.detail_wrap_enabled {
            return 0;
        }
        cache
            .max_line_width
            .saturating_sub(self.detail_viewport_width)
    }

    fn toggle_detail_wrap(&mut self) {
        self.detail_wrap_enabled = !self.detail_wrap_enabled;
        self.detail_hscroll = 0;
        self.detail_scroll = 0;
        self.detail_match_index = None;
    }

    fn scroll_detail_horizontal(&mut self, delta: isize) {
        let max = self.detail_max_hscroll();
        self.detail_hscroll = if delta < 0 {
            self.detail_hscroll.saturating_sub(delta.unsigned_abs())
        } else {
            self.detail_hscroll.saturating_add(delta as usize).min(max)
        };
    }

    fn step_detail_record(&mut self, delta: isize) {
        self.refresh_list();
        let Some(current_id) = self.detail_id.as_deref() else {
            return;
        };
        let Some(current_index) = self
            .rows
            .iter()
            .position(|summary| summary.id == current_id)
        else {
            return;
        };
        let last_index = self.rows.len().saturating_sub(1) as isize;
        let next_index = (current_index as isize + delta).clamp(0, last_index) as usize;
        if next_index == current_index {
            return;
        }
        let next_id = self.rows[next_index].id.clone();
        self.table_state.select(Some(next_index));
        self.detail_id = Some(next_id);
        self.detail_scroll = 0;
        self.detail_hscroll = 0;
        self.reset_websocket_state();
        self.structured.reset();
        self.detail_revision = u64::MAX;
        self.detail_text.clear();
        self.invalidate_detail_render();
        self.clear_detail_pane_cache();
        self.detail_error = None;
    }

    fn logical_line_to_visual(&self, line: usize) -> usize {
        if let Some(wrapped) = self.detail_wrap_cache() {
            return wrapped
                .logical_starts
                .get(line)
                .copied()
                .unwrap_or(wrapped.lines.len());
        }
        line
    }

    fn clamp_detail_scroll(&mut self) {
        let max = self.detail_max_scroll();
        self.detail_scroll = self.detail_scroll.min(max);
    }

    pub(crate) fn filter_label(&self) -> &str {
        if self.filter.is_empty() {
            "<none>"
        } else {
            &self.filter_text
        }
    }

    /// 处理一次按键事件。
    ///
    /// 优先响应 Ctrl-C、清空确认、搜索/过滤编辑状态和全局快捷键，再按当前视图分发。
    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> KeyAction {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return KeyAction::Quit;
        }

        if self.show_help {
            if matches!(
                key.code,
                KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q')
            ) {
                self.show_help = false;
            }
            return KeyAction::Continue;
        }
        if self.show_stats {
            return self.handle_stats_key(key);
        }
        if self.export_menu.is_some() {
            return self.handle_export_key(key);
        }
        if self.confirm_clear {
            return self.handle_clear_confirmation(key);
        }
        if self.search.editing {
            self.handle_search_input(key);
            return KeyAction::Continue;
        }
        if self.filter_editing {
            self.handle_filter_input(key);
            return KeyAction::Continue;
        }
        if key.code == KeyCode::Char('?') {
            self.show_help = true;
            return KeyAction::Continue;
        }
        if key.code == KeyCode::Char('q') {
            return KeyAction::Quit;
        }
        if key.code == KeyCode::Char('c') {
            self.clear_console();
            return KeyAction::Continue;
        }
        if key.code == KeyCode::Char('s') && self.view != View::Guide {
            self.search.begin_edit();
            return KeyAction::Continue;
        }
        if key.code == KeyCode::Char('i') {
            self.show_stats = true;
            self.stats_scroll = 0;
            return KeyAction::Continue;
        }

        match self.view {
            View::Guide => self.handle_guide_key(key),
            View::List => self.handle_list_key(key),
            View::Detail => self.handle_detail_key(key),
        }
    }

    fn handle_stats_key(&mut self, key: KeyEvent) -> KeyAction {
        match key.code {
            KeyCode::Esc | KeyCode::Char('i') | KeyCode::Char('q') => {
                self.show_stats = false;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.stats_scroll = self.stats_scroll.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.stats_scroll = self.stats_scroll.saturating_add(1);
            }
            KeyCode::PageUp => {
                self.stats_scroll = self
                    .stats_scroll
                    .saturating_sub(self.stats_page_size.max(1));
            }
            KeyCode::PageDown => {
                self.stats_scroll = self
                    .stats_scroll
                    .saturating_add(self.stats_page_size.max(1));
            }
            KeyCode::Home => self.stats_scroll = 0,
            KeyCode::End => self.stats_scroll = usize::MAX,
            _ => {}
        }
        KeyAction::Continue
    }

    fn handle_clear_confirmation(&mut self, key: KeyEvent) -> KeyAction {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.confirm_clear = false;
                self.clear_session();
                KeyAction::Continue
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.confirm_clear = false;
                KeyAction::Continue
            }
            KeyCode::Char('q') => KeyAction::Quit,
            _ => KeyAction::Continue,
        }
    }

    /// 返回按会话修订号缓存的统计信息；会话未变化时避免重复遍历全部摘要。
    pub(crate) fn cached_session_stats(&mut self) -> &stats::SessionStats {
        let revision = self.session.revision();
        let fresh = matches!(
            &self.stats_cache,
            Some((cached, _)) if *cached == revision
        );
        if !fresh {
            let summaries = self.session.shared_summaries();
            let computed = stats::SessionStats::from_summaries(&summaries);
            self.stats_cache = Some((revision, computed));
        }
        &self
            .stats_cache
            .as_ref()
            .expect("statistics cache was populated above")
            .1
    }

    /// 返回列表刷新时编译并缓存的搜索查询，供列表高亮复用。
    pub(crate) fn list_highlight_query(&self) -> Option<&search::SearchQuery> {
        self.list_highlight_query.as_ref()
    }

    /// 超过采样间隔时刷新系统与当前进程的资源占用。
    pub(crate) fn refresh_resources(&mut self) {
        self.resources.refresh();
    }

    /// 返回最新的系统与当前进程资源占用快照，必要时触发一次限频刷新。
    pub(crate) fn resource_snapshot(&mut self) -> ResourceStats {
        self.resources.refresh();
        self.resources.stats().clone()
    }

    fn begin_filter_edit(&mut self) {
        self.filter_editing = true;
        self.filter_cursor = self.filter_text.chars().count();
    }

    /// 处理终端粘贴：仅在过滤或搜索编辑状态下把清理控制字符后的文本插入到光标位置。
    pub(crate) fn handle_paste(&mut self, text: &str) -> bool {
        if !self.filter_editing && !self.search.editing {
            return false;
        }
        let sanitized = text
            .chars()
            .map(|character| {
                if character.is_control() {
                    ' '
                } else {
                    character
                }
            })
            .collect::<String>();
        if self.filter_editing {
            insert_at(&mut self.filter_text, &mut self.filter_cursor, &sanitized);
            true
        } else if self.search.editing {
            self.search.insert_text(&sanitized);
            true
        } else {
            false
        }
    }

    /// 在过滤输入状态下处理单次按键：支持光标移动、删除与行编辑，Enter 结束编辑，Esc 清空并结束编辑。
    fn handle_filter_input(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => {
                self.filter_editing = false;
            }
            KeyCode::Esc => {
                self.filter_text.clear();
                self.filter_cursor = 0;
                self.filter_editing = false;
            }
            KeyCode::Backspace => {
                delete_char_before(&mut self.filter_text, &mut self.filter_cursor)
            }
            KeyCode::Delete => delete_char_at(&mut self.filter_text, &mut self.filter_cursor),
            KeyCode::Left => self.filter_cursor = self.filter_cursor.saturating_sub(1),
            KeyCode::Right => {
                self.filter_cursor = (self.filter_cursor + 1).min(self.filter_text.chars().count());
            }
            KeyCode::Home => self.filter_cursor = 0,
            KeyCode::End => self.filter_cursor = self.filter_text.chars().count(),
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.filter_text.clear();
                self.filter_cursor = 0;
            }
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                delete_word_before(&mut self.filter_text, &mut self.filter_cursor);
            }
            KeyCode::Char(character)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                insert_char_at(&mut self.filter_text, &mut self.filter_cursor, character);
            }
            _ => {}
        }
    }

    /// 在搜索输入状态下处理单次按键，并按输入结果刷新、跳转或清空详情滚动。
    ///
    /// Enter 或 Esc 结束编辑并刷新列表；处于详情视图时，Enter 会跳到首个匹配行，Esc 会重置滚动位置。
    fn handle_search_input(&mut self, key: KeyEvent) {
        match self.search.handle_key(key) {
            SearchInputAction::Apply => {
                if self.view == View::Detail {
                    self.jump_to_first_detail_match();
                }
                self.refresh();
                if let Some(error) = self.search.error.clone() {
                    self.messages.push(format!("Invalid search: {error}"));
                }
            }
            SearchInputAction::Clear => {
                if self.view == View::Detail {
                    self.detail_scroll = 0;
                }
                self.refresh();
            }
            SearchInputAction::Refresh => self.refresh(),
            SearchInputAction::Edited => {}
        }
    }

    fn ensure_detail_matches(&mut self) {
        let version = self.detail_text_version;
        let options = self.search.options();
        let search_text = self.search.text.trim();
        let fresh = matches!(
            &self.detail_matches,
            Some(cache)
                if cache.version == version
                    && cache.options == options
                    && cache.search == search_text
        );
        if fresh {
            return;
        }
        let search = search_text.to_owned();
        self.detail_match_index = None;
        let lines = if search.is_empty() {
            self.search.error = None;
            Vec::new()
        } else {
            match search::SearchQuery::compile(&search, options) {
                Ok(Some(query)) => {
                    self.search.error = None;
                    self.detail_text
                        .lines()
                        .enumerate()
                        .filter_map(|(index, line)| query.is_match(line).then_some(index))
                        .collect()
                }
                Ok(None) => {
                    self.search.error = None;
                    Vec::new()
                }
                Err(error) => {
                    self.search.error = Some(error);
                    Vec::new()
                }
            }
        };
        self.detail_matches = Some(DetailMatchCache {
            version,
            search,
            options,
            lines,
        });
    }

    #[cfg(test)]
    fn detail_match_lines(&mut self) -> Vec<usize> {
        self.ensure_detail_matches();
        self.detail_matches
            .as_ref()
            .map(|cache| cache.lines.clone())
            .unwrap_or_default()
    }

    /// 返回详情搜索当前匹配序号（从 1 开始）和总匹配数；无匹配时返回 `None`。
    pub(crate) fn detail_search_position(&mut self) -> Option<(usize, usize)> {
        self.ensure_detail_matches();
        let cache = self.detail_matches.as_ref()?;
        let total = cache.lines.len();
        if total == 0 {
            return None;
        }
        let index = self
            .detail_match_index
            .filter(|&index| index < total)
            .unwrap_or_else(|| self.viewport_match_index(&cache.lines));
        Some((index + 1, total))
    }

    fn viewport_match_index(&self, matches: &[usize]) -> usize {
        matches
            .iter()
            .position(|&line| self.logical_line_to_visual(line) >= self.detail_scroll)
            .unwrap_or(matches.len().saturating_sub(1))
    }

    fn jump_to_first_detail_match(&mut self) {
        self.ensure_detail_matches();
        let first = self
            .detail_matches
            .as_ref()
            .and_then(|cache| cache.lines.first().copied());
        match first {
            Some(line) => {
                self.detail_match_index = Some(0);
                self.detail_scroll = self.logical_line_to_visual(line);
                self.clamp_detail_scroll();
            }
            None => self.detail_match_index = None,
        }
    }

    /// 在详情文本中按当前搜索词向前或向后跳到相邻匹配行，到达边界时环绕。
    fn jump_detail_match(&mut self, forward: bool) {
        self.ensure_detail_matches();
        let target = if let Some(cache) = self.detail_matches.as_ref() {
            let total = cache.lines.len();
            if total == 0 {
                None
            } else {
                let target_index = match self.detail_match_index.filter(|&index| index < total) {
                    Some(current) if forward => (current + 1) % total,
                    Some(current) => (current + total - 1) % total,
                    None if forward => cache
                        .lines
                        .iter()
                        .position(|&line| self.logical_line_to_visual(line) > self.detail_scroll)
                        .unwrap_or(0),
                    None => cache
                        .lines
                        .iter()
                        .rposition(|&line| self.logical_line_to_visual(line) < self.detail_scroll)
                        .unwrap_or(total - 1),
                };
                Some((target_index, cache.lines[target_index]))
            }
        } else {
            None
        };
        let Some((target_index, line)) = target else {
            self.detail_match_index = None;
            return;
        };
        self.detail_match_index = Some(target_index);
        self.detail_scroll = self.logical_line_to_visual(line);
        self.clamp_detail_scroll();
    }

    fn handle_guide_key(&mut self, key: KeyEvent) -> KeyAction {
        match key.code {
            KeyCode::Enter | KeyCode::Esc => {
                self.view = self.guide_return_view;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.guide_scroll = self.guide_scroll.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.guide_scroll = self.guide_scroll.saturating_add(1);
            }
            KeyCode::PageUp => {
                self.guide_scroll = self
                    .guide_scroll
                    .saturating_sub(self.guide_page_size.max(1));
            }
            KeyCode::PageDown => {
                self.guide_scroll = self
                    .guide_scroll
                    .saturating_add(self.guide_page_size.max(1));
            }
            KeyCode::Home => self.guide_scroll = 0,
            KeyCode::End => self.guide_scroll = usize::MAX,
            KeyCode::Char('r') => self.toggle_recording(),
            KeyCode::Char('x') => self.confirm_clear = true,
            KeyCode::Char('e') => return self.copy_proxy_env_action(),
            KeyCode::Char('t') => self.toggle_guide_qr(),
            KeyCode::Char('a') => self.cycle_guide_address(),
            KeyCode::Char('/') => {
                self.view = View::List;
                self.begin_filter_edit();
            }
            _ => {}
        }
        KeyAction::Continue
    }

    fn copy_proxy_env_action(&mut self) -> KeyAction {
        let Some(guide) = self.guide.as_ref() else {
            return KeyAction::Continue;
        };
        match &guide.proxy_env_command {
            Some(command) => KeyAction::CopyText {
                text: command.clone(),
                notice: "Copied proxy environment variables".to_owned(),
            },
            None => {
                self.messages
                    .push("Proxy environment variables are unavailable in reverse mode".to_owned());
                KeyAction::Continue
            }
        }
    }

    fn cycle_guide_address(&mut self) {
        let Some(guide) = self.guide.as_mut() else {
            return;
        };
        if !cycle_ip_guide_address(guide) {
            return;
        }
        let target_available = match self.guide_qr_target {
            GuideQrTarget::Proxy => !guide.qr_proxy_lines.is_empty(),
            GuideQrTarget::Ca => !guide.qr_ca_lines.is_empty(),
        };
        if !target_available {
            self.guide_qr_target = if !guide.qr_proxy_lines.is_empty() {
                GuideQrTarget::Proxy
            } else {
                GuideQrTarget::Ca
            };
        }
        if let Some(address) = guide.addresses.get(guide.selected_address) {
            self.messages.push(format!(
                "Using {} address {}",
                address.interface,
                crate::proxy::net::url_host(address.ip)
            ));
        }
    }

    fn toggle_guide_qr(&mut self) {
        let Some(guide) = self.guide.as_ref() else {
            return;
        };
        let next = self.guide_qr_target.next();
        let available = match next {
            GuideQrTarget::Proxy => !guide.qr_proxy_lines.is_empty(),
            GuideQrTarget::Ca => !guide.qr_ca_lines.is_empty(),
        };
        if !available {
            return;
        }
        self.guide_qr_target = next;
    }

    fn open_guide(&mut self) {
        if self.guide.is_none() {
            return;
        }
        self.guide_return_view = self.view;
        self.guide_scroll = 0;
        self.view = View::Guide;
    }

    fn handle_list_key(&mut self, key: KeyEvent) -> KeyAction {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::PageUp => self.move_selection(-(self.list_page_size as isize)),
            KeyCode::PageDown => self.move_selection(self.list_page_size as isize),
            KeyCode::Home => self.jump_selection(false),
            KeyCode::End => self.jump_selection(true),
            KeyCode::Char('f') => self.cycle_filter_preset(),
            KeyCode::Char('o') => self.cycle_list_sort(),
            KeyCode::Char('F') => self.toggle_follow(),
            KeyCode::Char('g') if self.guide.is_some() => self.open_guide(),
            KeyCode::Enter => self.open_detail(),
            KeyCode::Char('y') => return self.copy_curl_action(),
            KeyCode::Char('R') => self.replay_current_record(),
            KeyCode::Char('e') => self.open_export_menu(),
            KeyCode::Char('r') => self.toggle_recording(),
            KeyCode::Char('x') => self.confirm_clear = true,
            KeyCode::Char('/') => self.begin_filter_edit(),
            KeyCode::Esc => self.search.clear(),
            _ => {}
        }
        KeyAction::Continue
    }

    /// 处理详情视图的按键：切换面板、滚动详情、跳转搜索匹配，并支持录音开关、
    /// 清空确认以及返回列表后进入过滤编辑。
    fn handle_detail_key(&mut self, key: KeyEvent) -> KeyAction {
        if self.detail_pane == DetailPane::Structured && self.view == View::Detail {
            self.refresh_detail();
        }
        match key.code {
            KeyCode::Esc => self.return_to_list(),
            KeyCode::Tab => self.switch_detail_pane(true),
            KeyCode::BackTab => self.switch_detail_pane(false),
            KeyCode::Right | KeyCode::Char('l') if self.structured_tree_active() => {
                self.structured_expand_or_child()
            }
            KeyCode::Left | KeyCode::Char('h') if self.structured_tree_active() => {
                self.structured_collapse_or_parent()
            }
            KeyCode::Right | KeyCode::Char('l') => self.switch_detail_pane(true),
            KeyCode::Left | KeyCode::Char('h') => self.switch_detail_pane(false),
            KeyCode::Up | KeyCode::Char('k') if self.structured_tree_active() => {
                self.move_structured_selection(-1)
            }
            KeyCode::Down | KeyCode::Char('j') if self.structured_tree_active() => {
                self.move_structured_selection(1)
            }
            KeyCode::Enter | KeyCode::Char(' ') if self.structured_tree_active() => {
                self.structured_toggle_selected()
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if !(self.websocket_navigation_active() && self.select_websocket_frame(-1)) {
                    self.scroll_detail(-1);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !(self.websocket_navigation_active() && self.select_websocket_frame(1)) {
                    self.scroll_detail(1);
                }
            }
            KeyCode::Char('n') => self.jump_detail_match(true),
            KeyCode::Char('N') => self.jump_detail_match(false),
            KeyCode::Char('d') if self.websocket_navigation_active() => {
                self.cycle_websocket_filter()
            }
            KeyCode::Char('p') if self.websocket_navigation_active() => {
                return self.copy_websocket_payload_action();
            }
            KeyCode::Char('w') => self.toggle_detail_wrap(),
            KeyCode::Char('H') => self.scroll_detail_horizontal(-8),
            KeyCode::Char('L') => self.scroll_detail_horizontal(8),
            KeyCode::Char('[') => self.step_detail_record(-1),
            KeyCode::Char(']') => self.step_detail_record(1),
            KeyCode::PageUp => {
                let step = self.detail_page_step() as isize;
                self.scroll_detail(-step);
            }
            KeyCode::PageDown => {
                let step = self.detail_page_step() as isize;
                self.scroll_detail(step);
            }
            KeyCode::Home => {
                self.detail_scroll = 0;
                self.detail_match_index = None;
            }
            KeyCode::End => {
                self.detail_scroll = self.detail_max_scroll();
                self.detail_match_index = None;
            }
            KeyCode::Char('g') if self.guide.is_some() => self.open_guide(),
            KeyCode::Char('y') => return self.copy_curl_action(),
            KeyCode::Char('R') => self.replay_current_record(),
            KeyCode::Char('e') => self.open_export_menu(),
            KeyCode::Char('r') => self.toggle_recording(),
            KeyCode::Char('x') => self.confirm_clear = true,
            KeyCode::Char('/') => {
                self.return_to_list();
                self.begin_filter_edit();
            }
            _ => {}
        }
        KeyAction::Continue
    }

    fn replay_current_record(&mut self) {
        let id = match self.view {
            View::Detail => self.detail_id.clone(),
            View::List => self
                .table_state
                .selected()
                .and_then(|index| self.rows.get(index))
                .map(|summary| summary.id.clone()),
            View::Guide => None,
        };
        let Some(id) = id else {
            self.messages
                .push("No request selected to replay".to_owned());
            return;
        };
        let Some(record) = self.session.record(&id) else {
            self.messages
                .push(format!("Replay source record {id} is no longer available"));
            return;
        };
        let Some(replay) = self.replay.as_ref() else {
            self.messages
                .push("Replay requires a live proxy session".to_owned());
            return;
        };
        if let Err(error) = replay.replay(&record) {
            self.messages.push(format!("Replay failed: {error}"));
        }
    }

    fn copy_curl_action(&mut self) -> KeyAction {
        let id = match self.view {
            View::Detail => self.detail_id.clone(),
            _ => self
                .table_state
                .selected()
                .and_then(|index| self.rows.get(index))
                .map(|summary| summary.id.clone()),
        };
        let Some(id) = id else {
            self.messages
                .push("No request selected to copy curl command".to_owned());
            return KeyAction::Continue;
        };
        match self.session.record(&id) {
            Some(record) => KeyAction::CopyCurl(curl::curl_command(&record)),
            None => {
                self.messages
                    .push("Selected record is no longer available".to_owned());
                KeyAction::Continue
            }
        }
    }

    fn websocket_navigation_active(&self) -> bool {
        self.detail_pane == DetailPane::WebSocket && self.detail_is_websocket
    }

    fn reset_websocket_state(&mut self) {
        self.detail_is_websocket = false;
        self.ws_filter = WebSocketFilter::All;
        self.ws_selected = None;
        self.ws_scroll_to_selected = false;
    }

    fn select_websocket_frame(&mut self, delta: isize) -> bool {
        let Some(id) = self.detail_id.as_deref() else {
            return false;
        };
        let Some(record) = self.session.record(id) else {
            return false;
        };
        let Some(websocket) = &record.websocket else {
            self.ws_selected = None;
            return false;
        };
        let indices = websocket
            .messages
            .iter()
            .enumerate()
            .filter(|(_, message)| self.ws_filter.matches(message.direction))
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if indices.is_empty() {
            self.ws_selected = None;
            return false;
        }
        let position = match self
            .ws_selected
            .and_then(|selected| indices.iter().position(|&index| index == selected))
        {
            Some(position) => {
                (position as isize + delta).clamp(0, (indices.len() - 1) as isize) as usize
            }
            None if delta < 0 => indices.len() - 1,
            None => 0,
        };
        let selected = indices[position];
        if self.ws_selected != Some(selected) {
            self.ws_selected = Some(selected);
            self.ws_scroll_to_selected = true;
            self.detail_revision = u64::MAX;
        }
        true
    }

    fn cycle_websocket_filter(&mut self) {
        self.ws_filter = self.ws_filter.next();
        self.ws_selected = None;
        self.detail_scroll = 0;
        self.detail_match_index = None;
        self.detail_revision = u64::MAX;
    }

    fn copy_websocket_payload_action(&mut self) -> KeyAction {
        let Some(index) = self.ws_selected else {
            self.messages
                .push("No WebSocket frame selected (use ↑/↓)".to_owned());
            return KeyAction::Continue;
        };
        let Some(id) = self.detail_id.clone() else {
            return KeyAction::Continue;
        };
        let Some(record) = self.session.record(&id) else {
            return KeyAction::Continue;
        };
        let Some(message) = record
            .websocket
            .as_ref()
            .and_then(|websocket| websocket.messages.get(index))
        else {
            self.messages
                .push("Selected WebSocket frame is no longer available".to_owned());
            return KeyAction::Continue;
        };
        match detail::websocket_payload_text(message) {
            Ok(text) => KeyAction::CopyText {
                text,
                notice: format!("Copied WebSocket frame #{} payload", index + 1),
            },
            Err(error) => {
                self.messages
                    .push(format!("Copy WebSocket payload failed: {error}"));
                KeyAction::Continue
            }
        }
    }

    fn open_export_menu(&mut self) {
        let id = match self.view {
            View::Detail => self.detail_id.clone(),
            View::List => self
                .table_state
                .selected()
                .and_then(|index| self.rows.get(index))
                .map(|summary| summary.id.clone()),
            View::Guide => None,
        };
        if let Some(id) = id {
            self.export_record_id = Some(id);
            self.export_menu = Some(0);
        } else {
            self.messages
                .push("No request selected to export".to_owned());
        }
    }

    fn close_export_menu(&mut self) {
        self.export_menu = None;
        self.export_record_id = None;
    }

    fn handle_export_key(&mut self, key: KeyEvent) -> KeyAction {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.close_export_menu();
                KeyAction::Continue
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(selected) = self.export_menu {
                    self.export_menu = Some(selected.saturating_sub(1));
                }
                KeyAction::Continue
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(selected) = self.export_menu {
                    self.export_menu = Some((selected + 1).min(ExportAction::ALL.len() - 1));
                }
                KeyAction::Continue
            }
            KeyCode::Enter => {
                let Some(selected) = self.export_menu else {
                    return KeyAction::Continue;
                };
                match ExportAction::ALL.get(selected).copied() {
                    Some(action) => self.execute_export(action),
                    None => {
                        self.close_export_menu();
                        KeyAction::Continue
                    }
                }
            }
            KeyCode::Char(character) if character.is_ascii_digit() => {
                let index = character.to_digit(10).unwrap_or(0) as usize;
                if (1..=ExportAction::ALL.len()).contains(&index) {
                    self.export_menu = Some(index - 1);
                    self.execute_export(ExportAction::ALL[index - 1])
                } else {
                    KeyAction::Continue
                }
            }
            _ => KeyAction::Continue,
        }
    }

    fn execute_export(&mut self, action: ExportAction) -> KeyAction {
        let Some(id) = self.export_record_id.clone() else {
            self.close_export_menu();
            return KeyAction::Continue;
        };
        self.close_export_menu();
        let Some(record) = self.session.record(&id) else {
            self.messages
                .push("Record is no longer available".to_owned());
            return KeyAction::Continue;
        };
        let copied =
            match action {
                ExportAction::CopyResponseBody => export::response_body_for_copy(&record)
                    .map(|text| (text, "Copied response body")),
                ExportAction::CopyResponseHeaders => export::response_headers_text(&record)
                    .map(|text| (text, "Copied response headers")),
                ExportAction::CopyRequestBody => {
                    export::request_body_for_copy(&record).map(|text| (text, "Copied request body"))
                }
                ExportAction::CopyExchange => Ok((
                    export::exchange_text(&record),
                    "Copied request and response",
                )),
                ExportAction::SaveResponseBody => {
                    self.save_export_body(&record, "response", false);
                    return KeyAction::Continue;
                }
                ExportAction::SaveRequestBody => {
                    self.save_export_body(&record, "request", true);
                    return KeyAction::Continue;
                }
            };
        match copied {
            Ok((text, notice)) => KeyAction::CopyText {
                text,
                notice: notice.to_owned(),
            },
            Err(reason) => {
                self.messages.push(format!("Copy failed: {reason}"));
                KeyAction::Continue
            }
        }
    }

    fn save_export_body(&mut self, record: &Record, kind: &str, request: bool) {
        let bytes = if request {
            export::request_body_bytes(record)
        } else {
            export::response_body_bytes(record)
        };
        match bytes {
            Ok(bytes) => {
                let path = export::default_save_path(record, kind);
                match export::write_bytes(&path, &bytes) {
                    Ok(()) => self.messages.push(format!(
                        "Saved {kind} body: {} ({} bytes)",
                        path.display(),
                        bytes.len()
                    )),
                    Err(error) => self
                        .messages
                        .push(format!("Save {kind} body failed: {error}")),
                }
            }
            Err(reason) => self
                .messages
                .push(format!("Save {kind} body failed: {reason}")),
        }
    }

    fn jump_selection(&mut self, to_end: bool) {
        if self.rows.is_empty() {
            self.table_state.select(None);
            return;
        }
        let index = if to_end { self.rows.len() - 1 } else { 0 };
        self.table_state.select(Some(index));
    }

    fn cycle_filter_preset(&mut self) {
        let presets = filter_presets();
        let current = self.filter_text.trim();
        let next = match presets
            .iter()
            .position(|(_, expression)| expression == current)
        {
            Some(index) => (index + 1) % presets.len(),
            None => 0,
        };
        self.filter_text = presets[next].1.clone();
        self.filter_cursor = self.filter_text.chars().count();
        self.filter_editing = false;
    }

    fn cycle_list_sort(&mut self) {
        self.list_sort = self.list_sort.next();
        self.rows_revision = u64::MAX;
    }

    /// 返回列表当前是否处于跟随最新记录状态。
    pub(crate) fn follow_active(&self) -> bool {
        self.follow_enabled
            && self.list_sort == ListSort::Newest
            && self.table_state.offset() == 0
            && self.table_state.selected().is_none_or(|index| index == 0)
    }

    fn toggle_follow(&mut self) {
        if self.follow_active() {
            self.follow_enabled = false;
            self.messages.push("List frozen".to_owned());
            return;
        }
        self.follow_enabled = true;
        if self.list_sort != ListSort::Newest {
            self.list_sort = ListSort::Newest;
            self.rows_revision = u64::MAX;
        }
        if !self.rows.is_empty() {
            self.table_state.select(Some(0));
        }
        *self.table_state.offset_mut() = 0;
        self.messages.push("Following latest records".to_owned());
    }

    /// 返回详情页当前可见首行序号（从 1 开始）与总视觉行数。
    pub(crate) fn detail_line_position(&self) -> (usize, usize) {
        let total = self.detail_wrap.as_ref().map_or_else(
            || self.detail_text.lines().count(),
            |cache| cache.wrapped.lines.len(),
        );
        let current = if total == 0 {
            0
        } else {
            self.detail_scroll.saturating_add(1).min(total)
        };
        (current, total)
    }

    fn switch_detail_pane(&mut self, forward: bool) {
        self.detail_pane = if forward {
            self.detail_pane.next()
        } else {
            self.detail_pane.previous()
        };
        self.detail_scroll = 0;
        self.detail_hscroll = 0;
        self.detail_revision = u64::MAX;
        self.detail_match_index = None;
        if self.detail_pane == DetailPane::Structured {
            self.structured.mark_scroll_to_selected();
        }
    }

    pub(crate) fn structured_tree_active(&self) -> bool {
        self.detail_pane == DetailPane::Structured && self.structured.has_nodes()
    }

    fn mark_structured_changed(&mut self) {
        self.detail_revision = u64::MAX;
        self.detail_match_index = None;
    }

    fn move_structured_selection(&mut self, delta: isize) {
        if self.structured.move_selection(delta) {
            self.mark_structured_changed();
        }
    }

    fn structured_toggle_selected(&mut self) {
        if self.structured.toggle_selected() {
            self.mark_structured_changed();
        }
    }

    fn structured_collapse_or_parent(&mut self) {
        if self.structured.collapse_or_parent() {
            self.mark_structured_changed();
        }
    }

    fn structured_expand_or_child(&mut self) {
        if self.structured.expand_or_child() {
            self.mark_structured_changed();
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.rows.len();
        if len == 0 {
            self.table_state.select(None);
            return;
        }
        let current = self.table_state.selected().unwrap_or(0) as isize;
        let next = (current + delta).clamp(0, (len - 1) as isize) as usize;
        self.table_state.select(Some(next));
    }

    fn scroll_detail(&mut self, delta: isize) {
        self.detail_match_index = None;
        let max = self.detail_max_scroll();
        self.detail_scroll = if delta < 0 {
            self.detail_scroll.saturating_sub(delta.unsigned_abs())
        } else {
            self.detail_scroll.saturating_add(delta as usize).min(max)
        };
    }

    fn adjust_selection(&mut self) {
        if self.rows.is_empty() {
            self.table_state.select(None);
            return;
        }
        let selected = self.table_state.selected();
        match selected {
            Some(index) if index < self.rows.len() => {}
            Some(_) => {
                self.table_state.select(Some(self.rows.len() - 1));
            }
            None => {
                self.table_state.select(Some(0));
            }
        }
    }

    /// 重建列表后恢复选中项与视口位置。
    ///
    /// 列表为空或原本跟随最新记录时回到顶部，否则按之前选中的 ID 和顶部 ID 重新定位，
    /// 找不到时退回到合法范围。
    fn restore_selection(
        &mut self,
        selected_id: Option<&str>,
        top_id: Option<&str>,
        previous_offset: usize,
        follow_latest: bool,
    ) {
        if self.rows.is_empty() {
            self.table_state.select(None);
            *self.table_state.offset_mut() = 0;
            return;
        }
        if follow_latest {
            self.table_state.select(Some(0));
            *self.table_state.offset_mut() = 0;
            return;
        }
        if let Some(index) =
            selected_id.and_then(|id| self.rows.iter().position(|summary| summary.id == id))
        {
            self.table_state.select(Some(index));
        } else {
            self.adjust_selection();
        }
        if previous_offset == 0 {
            *self.table_state.offset_mut() = 0;
        } else if let Some(index) =
            top_id.and_then(|id| self.rows.iter().position(|summary| summary.id == id))
        {
            *self.table_state.offset_mut() = index;
        } else {
            *self.table_state.offset_mut() = previous_offset.min(self.rows.len() - 1);
        }
    }

    fn open_detail(&mut self) {
        let Some(summary) = self
            .table_state
            .selected()
            .and_then(|index| self.rows.get(index))
        else {
            return;
        };
        self.detail_id = Some(summary.id.clone());
        self.detail_pane = DetailPane::Overview;
        self.detail_scroll = 0;
        self.detail_hscroll = 0;
        self.reset_websocket_state();
        self.structured.reset();
        self.detail_text.clear();
        self.invalidate_detail_render();
        self.clear_detail_pane_cache();
        self.detail_error = None;
        self.detail_revision = u64::MAX;
        self.view = View::Detail;
    }

    fn return_to_list(&mut self) {
        self.view = View::List;
        self.detail_id = None;
        self.detail_scroll = 0;
        self.detail_hscroll = 0;
        self.reset_websocket_state();
        self.structured.reset();
        self.detail_revision = u64::MAX;
        self.detail_text.clear();
        self.invalidate_detail_render();
        self.clear_detail_pane_cache();
        self.detail_error = None;
    }

    fn toggle_recording(&mut self) {
        self.session.set_recording(!self.session.recording());
    }

    fn clear_session(&mut self) {
        self.session.clear();
        self.reset_after_clear();
    }

    fn clear_console(&mut self) {
        self.session.clear_console();
        self.reset_after_clear();
    }

    fn reset_after_clear(&mut self) {
        self.table_state.select(None);
        *self.table_state.offset_mut() = 0;
        self.rows.clear();
        self.rows_revision = u64::MAX;
        self.match_cache.clear();
        self.stats_cache = None;
        self.detail_id = None;
        self.detail_scroll = 0;
        self.detail_hscroll = 0;
        self.follow_enabled = true;
        self.reset_websocket_state();
        self.structured.reset();
        self.detail_revision = u64::MAX;
        self.detail_text.clear();
        self.invalidate_detail_render();
        self.clear_detail_pane_cache();
        self.detail_error = None;
        self.guide_return_view = View::List;
        if self.view == View::Detail {
            self.view = View::List;
        }
    }
}

/// 计算当前详情面板所依赖字段的指纹，用于记录更新时跳过无关面板的重新渲染。
fn structured_render_fingerprint(record_fingerprint: u64, state_version: u64) -> u64 {
    let mut hasher = DefaultHasher::new();
    record_fingerprint.hash(&mut hasher);
    state_version.hash(&mut hasher);
    hasher.finish()
}

fn pane_fingerprint(
    record: &Record,
    pane: DetailPane,
    websocket_filter: WebSocketFilter,
    websocket_selected: Option<usize>,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    std::mem::discriminant(&pane).hash(&mut hasher);
    match pane {
        DetailPane::Overview => {
            record.id.hash(&mut hasher);
            record.started_at.hash(&mut hasher);
            record.state.hash(&mut hasher);
            record.timing.hash(&mut hasher);
            record.direction.hash(&mut hasher);
            record.connection_type.hash(&mut hasher);
            record.client_addr.hash(&mut hasher);
            record.http_version.hash(&mut hasher);
            record.request.method.hash(&mut hasher);
            record.client_request_url.hash(&mut hasher);
            record.upstream_url.hash(&mut hasher);
            record.host_rewrite.hash(&mut hasher);
            record.connection.hash(&mut hasher);
            record.error.hash(&mut hasher);
        }
        DetailPane::Request => {
            record.request.method.hash(&mut hasher);
            record.client_request_url.hash(&mut hasher);
            record.http_version.hash(&mut hasher);
            record.upstream_url.hash(&mut hasher);
            record.host_rewrite.hash(&mut hasher);
            record.request.headers.hash(&mut hasher);
            record.request.body.hash(&mut hasher);
        }
        DetailPane::Response => {
            record.response.hash(&mut hasher);
        }
        DetailPane::Structured => {
            record.client_request_url.hash(&mut hasher);
            record.request.headers.hash(&mut hasher);
            record.request.body.hash(&mut hasher);
            record.response.hash(&mut hasher);
        }
        DetailPane::WebSocket => {
            record.connection_type.hash(&mut hasher);
            record.websocket.hash(&mut hasher);
            std::mem::discriminant(&websocket_filter).hash(&mut hasher);
            websocket_selected.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// 比较可缺失的排序字段；有值时按指定方向比较，缺失值始终排在最后。
fn compare_option<T: Ord>(left: Option<T>, right: Option<T>, descending: bool) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => {
            if descending {
                right.cmp(&left)
            } else {
                left.cmp(&right)
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn filter_presets() -> Vec<(&'static str, String)> {
    vec![
        ("all", String::new()),
        (
            "errors",
            "!state:pending !status:2xx !status:3xx".to_owned(),
        ),
        ("pending", "state:pending".to_owned()),
        ("slow", format!("duration:>={SLOW_REQUEST_MS}ms")),
        ("4xx", "status:4xx".to_owned()),
        ("5xx", "status:5xx".to_owned()),
    ]
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    use crossterm::event::KeyModifiers;

    use super::*;
    use crate::config::listen::{CA_HTTP_PORT, HTTP_PORT, IP_LISTEN};
    use crate::record::{
        Body, ConnectionType, Direction, Header, Record, RecordState, RequestData, ResponseData,
        Timing,
    };
    use crate::session::RuntimeMessages;

    fn loopback_listen_label() -> String {
        format!("127.0.0.1:{HTTP_PORT}")
    }

    fn lan_http_label() -> String {
        format!("192.168.1.5:{HTTP_PORT}")
    }

    fn lan_http_url() -> String {
        format!("http://192.168.1.5:{HTTP_PORT}")
    }

    fn lan_http_usage() -> String {
        format!("Set the client's HTTP proxy to 192.168.1.5:{HTTP_PORT}.")
    }

    fn lan_env_command() -> String {
        format!(
            "export HTTP_PROXY=http://192.168.1.5:{HTTP_PORT}\nexport HTTPS_PROXY=http://192.168.1.5:{HTTP_PORT}"
        )
    }

    fn lan_ca_url() -> String {
        format!("http://192.168.1.5:{CA_HTTP_PORT}/")
    }

    fn record(id: &str, method: &str, url: &str) -> Record {
        Record {
            id: id.to_owned(),
            started_at: "2026-12-16T12:00:00Z".to_owned(),
            http_version: "HTTP/1.1".to_owned(),
            client_addr: "127.0.0.1:50000".to_owned(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Http,
            client_request_url: url.to_owned(),
            upstream_url: None,
            host_rewrite: None,
            state: RecordState::Pending,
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
            response: None,
            error: None,
            websocket: None,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn app_with_two_records() -> App {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        session
            .start_record(record("first", "GET", "http://example.com/alpha"))
            .unwrap();
        session
            .start_record(record("second", "POST", "http://example.com/beta"))
            .unwrap();
        App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        )
    }

    #[test]
    fn filter_input_updates_rows_and_escape_clears_it() {
        let mut app = app_with_two_records();
        app.refresh();
        assert_eq!(app.rows.len(), 2);

        app.handle_key(key(KeyCode::Char('/')));
        for character in "method:post".chars() {
            app.handle_key(key(KeyCode::Char(character)));
            app.refresh();
        }
        assert!(app.filter_editing);
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.rows[0].id, "second");

        app.handle_key(key(KeyCode::Enter));
        app.refresh();
        assert!(!app.filter_editing);
        assert_eq!(app.rows.len(), 1);

        app.handle_key(key(KeyCode::Char('/')));
        app.handle_key(key(KeyCode::Esc));
        app.refresh();
        assert_eq!(app.filter_text, "");
        assert_eq!(app.rows.len(), 2);
    }

    #[test]
    fn search_filters_the_list_and_escape_clears_it() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Char('s')));
        assert!(app.search.editing);
        for character in "alpha".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        app.handle_key(key(KeyCode::Enter));

        assert!(!app.search.editing);
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.rows[0].id, "first");

        app.handle_key(key(KeyCode::Char('s')));
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.search.text, "");
        assert_eq!(app.rows.len(), 2);
    }

    #[test]
    fn detail_search_jumps_to_the_first_matching_line() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        app.handle_key(key(KeyCode::Char('s')));
        for character in "Timeline".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        app.handle_key(key(KeyCode::Enter));

        assert!(!app.search.editing);
        let line = app
            .detail_text
            .lines()
            .position(|line| line.contains("Timeline"))
            .unwrap();
        assert_eq!(app.detail_scroll, line);
    }

    #[test]
    fn detail_search_next_and_previous_walk_through_matching_lines() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        app.search.text = "HTTP".to_owned();
        let matches = app.detail_match_lines();
        assert!(matches.len() > 1);

        app.detail_scroll = matches[0];
        app.handle_key(key(KeyCode::Char('n')));
        assert_eq!(app.detail_scroll, matches[1]);
        app.handle_key(key(KeyCode::Char('N')));
        assert_eq!(app.detail_scroll, matches[0]);
    }

    #[test]
    fn rows_put_the_newest_record_first() {
        let mut app = app_with_two_records();
        app.refresh();

        assert_eq!(app.rows[0].id, "second");
        assert_eq!(app.rows[1].id, "first");
        assert_eq!(app.table_state.selected(), Some(0));
    }

    #[test]
    fn top_view_follows_the_newest_records() {
        let mut app = app_with_two_records();
        app.refresh();
        app.session
            .start_record(record("third", "DELETE", "http://example.com/gamma"))
            .unwrap();
        app.refresh();

        assert_eq!(app.table_state.selected(), Some(0));
        assert_eq!(app.table_state.offset(), 0);
        assert_eq!(app.rows[0].id, "third");
        app.session
            .start_record(record("fourth", "PUT", "http://example.com/delta"))
            .unwrap();
        app.refresh();

        assert_eq!(
            app.rows
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["fourth", "third", "second", "first"]
        );
        assert_eq!(app.table_state.selected(), Some(0));
        assert_eq!(app.table_state.offset(), 0);
    }

    #[test]
    fn history_selection_and_viewport_survive_new_records() {
        let mut app = app_with_two_records();
        app.refresh();
        *app.table_state.offset_mut() = 1;
        app.table_state.select(Some(1));
        app.session
            .start_record(record("third", "DELETE", "http://example.com/gamma"))
            .unwrap();
        app.refresh();

        assert_eq!(app.table_state.selected(), Some(2));
        assert_eq!(app.rows[2].id, "first");
        assert_eq!(app.table_state.offset(), 2);
        assert_eq!(app.rows[2].id, "first");
    }

    #[test]
    fn clearing_requires_confirmation() {
        let mut app = app_with_two_records();
        app.refresh();

        app.handle_key(key(KeyCode::Char('x')));
        assert!(app.confirm_clear);
        app.handle_key(key(KeyCode::Char('n')));
        assert!(!app.confirm_clear);
        assert_eq!(app.session.len(), 2);

        app.handle_key(key(KeyCode::Char('x')));
        app.handle_key(key(KeyCode::Char('y')));
        app.refresh();
        assert_eq!(app.session.len(), 0);
        assert!(app.rows.is_empty());
    }

    #[test]
    fn console_clear_needs_no_confirmation_and_shows_new_records() {
        let mut app = app_with_two_records();
        app.refresh();

        app.handle_key(key(KeyCode::Char('c')));

        assert!(!app.confirm_clear);
        assert!(app.session.is_empty());
        assert!(app.rows.is_empty());
        app.refresh();
        assert!(app.rows.is_empty());

        app.session
            .start_record(record("third", "GET", "http://example.com/gamma"))
            .unwrap();
        app.refresh();
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.rows[0].id, "third");
    }

    #[test]
    fn detail_round_trip_preserves_selection() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.table_state.selected(), Some(1));

        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        assert_eq!(app.view, View::Detail);
        assert_eq!(app.detail_id.as_deref(), Some("first"));
        assert!(app.detail_text.contains("alpha"));

        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.view, View::List);
        assert_eq!(app.table_state.selected(), Some(1));
    }

    #[test]
    fn detail_tabs_cycle_through_panes() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.view, View::Detail);
        assert_eq!(app.detail_pane, DetailPane::Overview);

        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.detail_pane, DetailPane::Request);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.detail_pane, DetailPane::Response);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.detail_pane, DetailPane::Structured);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.detail_pane, DetailPane::WebSocket);
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.detail_pane, DetailPane::Overview);
        app.handle_key(key(KeyCode::BackTab));
        assert_eq!(app.detail_pane, DetailPane::WebSocket);
        app.handle_key(key(KeyCode::Right));
        assert_eq!(app.detail_pane, DetailPane::Overview);
        app.handle_key(key(KeyCode::Left));
        assert_eq!(app.detail_pane, DetailPane::WebSocket);
        app.handle_key(key(KeyCode::Char('l')));
        assert_eq!(app.detail_pane, DetailPane::Overview);
        app.handle_key(key(KeyCode::Char('h')));
        assert_eq!(app.detail_pane, DetailPane::WebSocket);
    }

    fn app_with_long_record() -> App {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        let url = format!("http://example.com/{}", "a".repeat(200));
        session.start_record(record("long", "GET", &url)).unwrap();
        App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        )
    }

    #[test]
    fn wrapped_detail_scroll_reaches_the_last_line() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = app_with_long_record();
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &mut app))
            .unwrap();

        app.handle_key(key(KeyCode::End));
        let lines = app.visible_detail_lines();
        let last = lines
            .last()
            .unwrap()
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(last.contains("none"), "last visible line was {last:?}");

        let at_end = app.detail_scroll;
        app.handle_key(key(KeyCode::PageDown));
        assert_eq!(app.detail_scroll, at_end);
    }

    #[test]
    fn detail_search_jump_accounts_for_wrapped_lines() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = app_with_long_record();
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &mut app))
            .unwrap();

        app.search.text = "Error".to_owned();
        app.jump_to_first_detail_match();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &mut app))
            .unwrap();
        let visible = app
            .visible_detail_lines()
            .iter()
            .flat_map(|line| line.spans.iter())
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert!(visible.contains("Error"), "visible lines were {visible:?}");
    }

    #[test]
    fn search_cache_refreshes_when_a_matching_record_changes() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        let token = session
            .start_record(record("first", "GET", "http://example.com/alpha"))
            .unwrap();
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            Arc::clone(&session),
            RuntimeMessages::new(),
            None,
            None,
        );
        app.search.text = "alpha".to_owned();
        app.refresh();
        assert_eq!(app.rows.len(), 1);

        session.update_record(&token, |record| {
            record.client_request_url = "http://example.com/beta".to_owned();
        });
        app.refresh();
        assert!(app.rows.is_empty());

        session.update_record(&token, |record| {
            record.client_request_url = "http://example.com/alpha".to_owned();
        });
        app.refresh();
        assert_eq!(app.rows.len(), 1);
    }

    #[test]
    fn detail_refresh_ignores_unrelated_record_updates() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        let revision = app.detail_revision;

        app.session
            .start_record(record("third", "GET", "http://example.com/gamma"))
            .unwrap();
        app.refresh_detail();

        assert_eq!(app.detail_revision, revision);
    }

    #[test]
    fn data_revision_tracks_session_and_messages() {
        let app = app_with_two_records();
        let (session_revision, _, _) = app.data_revision();
        app.session
            .start_record(record("third", "GET", "http://example.com/gamma"))
            .unwrap();
        assert_ne!(app.data_revision().0, session_revision);

        let (_, messages_revision, _) = app.data_revision();
        app.messages.push("hello");
        assert_ne!(app.data_revision().1, messages_revision);

        let (_, _, activity_revision) = app.data_revision();
        app.activity
            .record_forward_request("192.168.1.5:50000".parse().unwrap());
        assert_ne!(app.data_revision().2, activity_revision);
    }

    #[test]
    fn home_and_end_jump_list_selection() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::End));
        assert_eq!(app.table_state.selected(), Some(1));
        app.handle_key(key(KeyCode::Home));
        assert_eq!(app.table_state.selected(), Some(0));
    }

    #[test]
    fn guide_can_be_reopened_from_the_list_with_g() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        let guide = GuideInfo {
            proxy_label: lan_http_label(),
            proxy_url: lan_http_url(),
            proxy_usage: lan_http_usage(),
            proxy_env_command: Some(lan_env_command()),
            socks_label: None,
            http3_url: None,
            ca_url: None,
            ca_fingerprint_sha256: "00".repeat(32),
            qr_proxy_lines: Vec::new(),
            qr_ca_lines: Vec::new(),
            warnings: Vec::new(),
            ca_error: None,
            addresses: Vec::new(),
            selected_address: 0,
            source: None,
        };
        let mut app = App::new(
            AccessMode::Ip,
            IP_LISTEN.to_string(),
            session,
            RuntimeMessages::new(),
            Some(guide),
            None,
        );
        assert_eq!(app.view, View::Guide);
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.view, View::List);
        app.handle_key(key(KeyCode::Char('g')));
        assert_eq!(app.view, View::Guide);
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.view, View::List);
    }

    #[test]
    fn guide_address_key_cycles_local_addresses_and_reports_the_selection() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        let guide = crate::tui::guide::render_ip_guide(
            GuideSource {
                proxy_addr: IP_LISTEN,
                socks_addr: Some(crate::config::listen::IP_SOCKS_LISTEN),
                direction: ProxyDirection::Forward,
                ca_addr: Some(crate::config::listen::CA_HTTP_LISTEN),
                ca_error: None,
                http3_addr: None,
                ca_fingerprint_sha256: "00".repeat(32),
            },
            vec![
                GuideAddress {
                    interface: "en0".to_owned(),
                    ip: "192.168.1.5".parse().unwrap(),
                },
                GuideAddress {
                    interface: "en1".to_owned(),
                    ip: "10.0.0.8".parse().unwrap(),
                },
            ],
            0,
        );
        let mut app = App::new(
            AccessMode::Ip,
            IP_LISTEN.to_string(),
            session,
            RuntimeMessages::new(),
            Some(guide),
            None,
        );

        app.handle_key(key(KeyCode::Char('a')));

        let guide = app.guide.as_ref().unwrap();
        assert_eq!(guide.selected_address, 1);
        assert_eq!(guide.proxy_label, "10.0.0.8:28600");
        assert!(
            app.messages
                .latest()
                .is_some_and(|message| { message.contains("en1") && message.contains("10.0.0.8") })
        );

        app.handle_key(key(KeyCode::Char('a')));
        assert_eq!(app.guide.as_ref().unwrap().proxy_label, "192.168.1.5:28600");
    }

    #[test]
    fn filter_editing_supports_cursor_movement_and_word_deletion() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Char('/')));
        for character in "method:get host:example".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        let control = |code| KeyEvent::new(code, KeyModifiers::CONTROL);
        app.handle_key(control(KeyCode::Char('w')));
        assert_eq!(app.filter_text, "method:get ");
        assert_eq!(app.filter_cursor, 11);
        app.handle_key(key(KeyCode::Home));
        app.handle_key(key(KeyCode::Delete));
        assert_eq!(app.filter_text, "ethod:get ");
        assert_eq!(app.filter_cursor, 0);
        app.handle_key(key(KeyCode::End));
        app.handle_key(key(KeyCode::Left));
        app.handle_key(key(KeyCode::Backspace));
        assert_eq!(app.filter_text, "ethod:ge ");
        app.handle_key(control(KeyCode::Char('u')));
        assert_eq!(app.filter_text, "");
        assert_eq!(app.filter_cursor, 0);
    }

    #[test]
    fn paste_inserts_sanitized_text_only_while_editing() {
        let mut app = app_with_two_records();
        app.refresh();
        assert!(!app.handle_paste("ignored"));

        app.handle_key(key(KeyCode::Char('/')));
        app.handle_key(key(KeyCode::Char('h')));
        app.handle_key(key(KeyCode::Char('t')));
        app.handle_key(key(KeyCode::Home));
        assert!(app.handle_paste("p\t"));
        assert_eq!(app.filter_text, "p ht");
        assert_eq!(app.filter_cursor, 2);

        app.handle_key(key(KeyCode::Esc));
        app.handle_key(key(KeyCode::Char('s')));
        assert!(app.handle_paste("ignored"));
        assert_eq!(app.search.text, "ignored");
    }

    #[test]
    fn detail_search_position_reports_current_match_and_total() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        app.search.text = "HTTP".to_owned();
        app.jump_to_first_detail_match();

        let (current, total) = app.detail_search_position().unwrap();
        assert_eq!(current, 1);
        assert!(total > 1);

        app.handle_key(key(KeyCode::Char('n')));
        let (current, total_after) = app.detail_search_position().unwrap();
        assert_eq!(current, 2);
        assert_eq!(total_after, total);
    }

    #[test]
    fn r_uppercase_replay_reports_when_no_live_proxy_is_available() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Char('R')));
        assert_eq!(
            app.messages.latest().as_deref(),
            Some("Replay requires a live proxy session")
        );

        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        app.session.clear();
        app.handle_key(key(KeyCode::Char('R')));
        assert!(
            app.messages
                .latest()
                .is_some_and(|message| message.contains("is no longer available"))
        );
    }

    #[test]
    fn y_copies_curl_in_list_and_detail() {
        let mut app = app_with_two_records();
        app.refresh();
        assert_eq!(
            app.handle_key(key(KeyCode::Char('y'))),
            KeyAction::CopyCurl(
                "curl --http1.1 -X POST 'http://example.com/beta' -H 'User-Agent:' -H 'Accept:'"
                    .to_owned()
            )
        );
        assert_eq!(app.handle_key(key(KeyCode::Char('Y'))), KeyAction::Continue);

        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        assert_eq!(
            app.handle_key(key(KeyCode::Char('y'))),
            KeyAction::CopyCurl(
                "curl --http1.1 'http://example.com/alpha' -H 'User-Agent:' -H 'Accept:'"
                    .to_owned()
            )
        );
    }

    #[test]
    fn search_text_cache_is_reused_across_queries_and_cleared_with_the_session() {
        let mut app = app_with_two_records();
        app.search.text = "alpha".to_owned();
        app.refresh();
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.match_cache.search_entry_count(), 2);
        let cached_bytes = app.match_cache.search_cached_bytes();
        assert!(cached_bytes > 0);

        app.search.text = "beta".to_owned();
        app.refresh();
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.match_cache.search_entry_count(), 2);
        assert_eq!(app.match_cache.search_cached_bytes(), cached_bytes);

        app.handle_key(key(KeyCode::Char('x')));
        app.handle_key(key(KeyCode::Char('y')));
        assert_eq!(app.match_cache.search_entry_count(), 0);
        assert_eq!(app.match_cache.search_cached_bytes(), 0);
    }

    #[test]
    fn detail_search_next_wraps_without_sticking_in_the_last_page() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = app_with_long_record();
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        app.detail_text = (0..40)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\nneedle one\nneedle two";
        app.invalidate_detail_render();
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &mut app))
            .unwrap();

        app.search.text = "needle".to_owned();
        app.jump_to_first_detail_match();
        assert_eq!(app.detail_match_index, Some(0));
        assert_eq!(app.detail_search_position(), Some((1, 2)));

        app.handle_key(key(KeyCode::Char('n')));
        assert_eq!(app.detail_match_index, Some(1));
        assert_eq!(app.detail_search_position(), Some((2, 2)));

        app.handle_key(key(KeyCode::Char('n')));
        assert_eq!(app.detail_match_index, Some(0));
        assert_eq!(app.detail_search_position(), Some((1, 2)));

        app.handle_key(key(KeyCode::Char('N')));
        assert_eq!(app.detail_match_index, Some(1));
        assert_eq!(app.detail_search_position(), Some((2, 2)));
    }

    #[test]
    fn leaving_detail_releases_detail_text_and_caches() {
        let mut app = app_with_long_record();
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        app.prepare_detail_render(40, 5);
        assert!(!app.detail_text.is_empty());
        assert!(app.detail_styled.is_some());
        assert!(app.detail_wrap.is_some());

        app.handle_key(key(KeyCode::Esc));

        assert_eq!(app.view, View::List);
        assert!(app.detail_text.is_empty());
        assert!(app.detail_styled.is_none());
        assert!(app.detail_wrap.is_none());
        assert!(app.detail_matches.is_none());
        assert!(app.detail_pane_cache.is_empty());
        assert_eq!(app.detail_pane_cache_bytes, 0);
    }

    #[test]
    fn switching_back_to_a_rendered_pane_reuses_cached_text() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        let overview_fingerprint = app.detail_rendered_fingerprint.unwrap();
        app.detail_pane_cache.insert(
            DetailPane::Overview,
            CachedPane {
                fingerprint: overview_fingerprint,
                text: "cached overview".to_owned(),
            },
        );
        app.detail_pane_cache_bytes = "cached overview".len();

        app.handle_key(key(KeyCode::Tab));
        app.refresh_detail();
        assert_ne!(app.detail_text, "cached overview");

        app.handle_key(key(KeyCode::BackTab));
        app.refresh_detail();
        assert_eq!(app.detail_text, "cached overview");
    }

    fn minimal_guide() -> GuideInfo {
        GuideInfo {
            proxy_label: lan_http_label(),
            proxy_url: lan_http_url(),
            proxy_usage: lan_http_usage(),
            proxy_env_command: Some(lan_env_command()),
            socks_label: None,
            http3_url: None,
            ca_url: None,
            ca_fingerprint_sha256: "00".repeat(32),
            qr_proxy_lines: Vec::new(),
            qr_ca_lines: Vec::new(),
            warnings: Vec::new(),
            ca_error: None,
            addresses: Vec::new(),
            selected_address: 0,
            source: None,
        }
    }

    #[test]
    fn guide_env_copy_handles_reverse_and_qr_prefers_available_target() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        let mut guide = minimal_guide();
        guide.proxy_env_command = None;
        guide.ca_url = Some(lan_ca_url());
        guide.qr_ca_lines = Vec::new();
        guide.qr_proxy_lines = vec!["##".to_owned()];
        let mut app = App::new(
            AccessMode::Ip,
            IP_LISTEN.to_string(),
            session,
            RuntimeMessages::new(),
            Some(guide),
            None,
        );
        assert_eq!(app.guide_qr_target, GuideQrTarget::Proxy);

        app.handle_key(key(KeyCode::Char('t')));
        assert_eq!(app.guide_qr_target, GuideQrTarget::Proxy);
        let action = app.handle_key(key(KeyCode::Char('e')));
        assert_eq!(action, KeyAction::Continue);
        assert!(
            app.messages
                .latest()
                .is_some_and(|message| message.contains("reverse mode"))
        );
    }

    #[test]
    fn guide_returns_to_the_view_it_was_opened_from() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        session
            .start_record(record("first", "GET", "http://example.com/alpha"))
            .unwrap();
        let mut app = App::new(
            AccessMode::Ip,
            IP_LISTEN.to_string(),
            session,
            RuntimeMessages::new(),
            Some(minimal_guide()),
            None,
        );
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.view, View::List);
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        assert_eq!(app.view, View::Detail);

        app.handle_key(key(KeyCode::Char('g')));
        assert_eq!(app.view, View::Guide);
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.view, View::Detail);

        app.handle_key(key(KeyCode::Char('g')));
        assert_eq!(app.view, View::Guide);
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.view, View::Detail);
    }

    #[test]
    fn guide_view_skips_list_refresh_until_list_is_visible() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        session
            .start_record(record("first", "GET", "http://example.com/alpha"))
            .unwrap();
        let mut app = App::new(
            AccessMode::Ip,
            IP_LISTEN.to_string(),
            session,
            RuntimeMessages::new(),
            Some(minimal_guide()),
            None,
        );
        app.refresh();
        assert!(app.rows.is_empty());

        app.handle_key(key(KeyCode::Enter));
        app.refresh();
        assert_eq!(app.rows.len(), 1);
    }

    #[test]
    fn refresh_detail_skips_render_when_pane_fields_are_unchanged() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        let token = session
            .start_record(record("first", "GET", "http://example.com/alpha"))
            .unwrap();
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            Arc::clone(&session),
            RuntimeMessages::new(),
            None,
            None,
        );
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        app.handle_key(key(KeyCode::Tab));
        app.refresh_detail();
        let version = app.detail_text_version;
        let text = app.detail_text.clone();

        session.update_record(&token, |record| {
            record.response = Some(crate::record::ResponseData {
                status_code: 200,
                headers: Vec::new(),
                body: None,
            });
        });
        app.refresh_detail();
        assert_eq!(app.detail_text_version, version);
        assert_eq!(app.detail_text, text);

        app.handle_key(key(KeyCode::Tab));
        app.refresh_detail();
        assert_ne!(app.detail_text_version, version);
        assert!(app.detail_text.contains("Status: 200"));
    }

    #[test]
    fn help_overlay_toggles_and_blocks_other_keys() {
        let mut app = app_with_two_records();
        app.refresh();
        let recording = app.session.recording();

        assert_eq!(app.handle_key(key(KeyCode::Char('?'))), KeyAction::Continue);
        assert!(app.show_help);
        assert_eq!(app.handle_key(key(KeyCode::Char('r'))), KeyAction::Continue);
        assert_eq!(app.session.recording(), recording);
        assert_eq!(app.handle_key(key(KeyCode::Char('q'))), KeyAction::Continue);
        assert!(!app.show_help);

        app.handle_key(key(KeyCode::Char('?')));
        assert!(app.show_help);
        app.handle_key(key(KeyCode::Esc));
        assert!(!app.show_help);
    }

    #[test]
    fn brackets_switch_detail_records_and_keep_pane() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        app.handle_key(key(KeyCode::Tab));
        app.refresh_detail();
        assert_eq!(app.detail_pane, DetailPane::Request);
        assert_eq!(app.detail_id.as_deref(), Some("second"));

        app.handle_key(key(KeyCode::Char('[')));
        assert_eq!(app.detail_id.as_deref(), Some("second"));

        app.handle_key(key(KeyCode::Char(']')));
        assert_eq!(app.detail_id.as_deref(), Some("first"));
        assert_eq!(app.detail_pane, DetailPane::Request);
        assert_eq!(app.table_state.selected(), Some(1));
        app.refresh_detail();
        assert!(app.detail_text.contains("alpha"));

        app.handle_key(key(KeyCode::Char('[')));
        assert_eq!(app.detail_id.as_deref(), Some("second"));
        assert_eq!(app.detail_pane, DetailPane::Request);
        app.refresh_detail();
        assert!(app.detail_text.contains("beta"));
    }

    #[test]
    fn brackets_switch_detail_records_after_new_records_arrive() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        assert_eq!(app.detail_id.as_deref(), Some("second"));

        app.session
            .start_record(record("third", "GET", "http://example.com/gamma"))
            .unwrap();
        app.handle_key(key(KeyCode::Char('[')));

        assert_eq!(app.detail_id.as_deref(), Some("third"));
        assert_eq!(app.rows[0].id, "third");
        assert_eq!(app.table_state.selected(), Some(0));
    }

    #[test]
    fn w_toggles_wrap_and_horizontal_scroll_clamps() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = app_with_long_record();
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &mut app))
            .unwrap();
        let logical_lines = app.detail_text.lines().count();
        let wrapped_lines = app.detail_wrap.as_ref().unwrap().wrapped.lines.len();
        assert!(wrapped_lines > logical_lines);

        app.handle_key(key(KeyCode::Char('w')));
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &mut app))
            .unwrap();
        assert!(!app.detail_wrap_enabled);
        assert_eq!(
            app.detail_wrap.as_ref().unwrap().wrapped.lines.len(),
            logical_lines
        );

        for _ in 0..200 {
            app.handle_key(key(KeyCode::Char('L')));
        }
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &mut app))
            .unwrap();
        let max_hscroll = app.detail_max_hscroll();
        assert!(max_hscroll > 0);
        assert_eq!(app.detail_hscroll, max_hscroll);

        app.handle_key(key(KeyCode::Char('H')));
        assert_eq!(app.detail_hscroll, max_hscroll.saturating_sub(8));

        app.handle_key(key(KeyCode::Char('w')));
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &mut app))
            .unwrap();
        assert!(app.detail_wrap_enabled);
        assert_eq!(app.detail_hscroll, 0);
    }

    fn record_with_duration(id: &str, method: &str, url: &str, duration_ms: Option<u64>) -> Record {
        let mut record = record(id, method, url);
        record.timing.completed_ms = duration_ms;
        record
    }

    fn app_with_durations() -> App {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        for (id, duration) in [
            ("slow", Some(900)),
            ("fast", Some(100)),
            ("tie-old", Some(500)),
            ("pending", None),
            ("medium", Some(500)),
        ] {
            session
                .start_record(record_with_duration(
                    id,
                    "GET",
                    &format!("http://example.com/{id}"),
                    duration,
                ))
                .unwrap();
        }
        App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        )
    }

    fn row_ids(app: &App) -> Vec<&str> {
        app.rows.iter().map(|summary| summary.id.as_str()).collect()
    }

    #[test]
    fn o_cycles_sort_modes() {
        let mut app = app_with_durations();
        app.refresh();
        assert_eq!(app.list_sort, ListSort::Newest);
        assert_eq!(
            row_ids(&app),
            vec!["medium", "pending", "tie-old", "fast", "slow"]
        );

        app.handle_key(key(KeyCode::Char('o')));
        app.refresh();
        assert_eq!(app.list_sort, ListSort::DurationDesc);
        assert_eq!(
            row_ids(&app),
            vec!["slow", "medium", "tie-old", "fast", "pending"]
        );

        app.handle_key(key(KeyCode::Char('o')));
        app.refresh();
        assert_eq!(app.list_sort, ListSort::DurationAsc);
        assert_eq!(
            row_ids(&app),
            vec!["fast", "medium", "tie-old", "slow", "pending"]
        );

        for expected in [ListSort::StatusDesc, ListSort::SizeDesc, ListSort::SizeAsc] {
            app.handle_key(key(KeyCode::Char('o')));
            app.refresh();
            assert_eq!(app.list_sort, expected);
            assert_eq!(
                row_ids(&app),
                vec!["medium", "pending", "tie-old", "fast", "slow"]
            );
        }

        app.handle_key(key(KeyCode::Char('o')));
        app.refresh();
        assert_eq!(app.list_sort, ListSort::Newest);
        assert_eq!(
            row_ids(&app),
            vec!["medium", "pending", "tie-old", "fast", "slow"]
        );
    }

    fn app_with_status_and_size_records() -> App {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        for (id, status, size, duration) in [
            ("r200", Some(200_u16), Some(100_u64), Some(10_u64)),
            ("r503-old", Some(503), Some(50), Some(20)),
            ("pending", None, None, None),
            ("r404", Some(404), Some(5000), Some(30)),
            ("r503-new", Some(503), Some(200), Some(40)),
        ] {
            let mut record =
                record_with_duration(id, "GET", &format!("http://example.com/{id}"), duration);
            record.response = status.map(|status| ResponseData {
                status_code: status,
                headers: Vec::new(),
                body: size.map(|size| Body {
                    data_base64: String::new(),
                    captured_bytes: size,
                    total_bytes: Some(size),
                    truncated: false,
                }),
            });
            session.start_record(record).unwrap();
        }
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        );
        app.refresh();
        app
    }

    #[test]
    fn o_sorts_by_status_and_response_size_with_missing_values_last() {
        let mut app = app_with_status_and_size_records();
        assert_eq!(
            row_ids(&app),
            vec!["r503-new", "r404", "pending", "r503-old", "r200"]
        );

        for _ in 0..3 {
            app.handle_key(key(KeyCode::Char('o')));
        }
        app.refresh();
        assert_eq!(app.list_sort, ListSort::StatusDesc);
        assert_eq!(
            row_ids(&app),
            vec!["r503-new", "r503-old", "r404", "r200", "pending"]
        );

        app.handle_key(key(KeyCode::Char('o')));
        app.refresh();
        assert_eq!(app.list_sort, ListSort::SizeDesc);
        assert_eq!(
            row_ids(&app),
            vec!["r404", "r503-new", "r200", "r503-old", "pending"]
        );

        app.handle_key(key(KeyCode::Char('o')));
        app.refresh();
        assert_eq!(app.list_sort, ListSort::SizeAsc);
        assert_eq!(
            row_ids(&app),
            vec!["r503-old", "r200", "r503-new", "r404", "pending"]
        );

        app.handle_key(key(KeyCode::Char('o')));
        app.refresh();
        assert_eq!(app.list_sort, ListSort::Newest);
        assert_eq!(
            row_ids(&app),
            vec!["r503-new", "r404", "pending", "r503-old", "r200"]
        );
    }

    #[test]
    fn o_sort_preserves_selected_record_and_does_not_follow_newest() {
        let mut app = app_with_durations();
        app.refresh();
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.rows[1].id, "pending");

        app.handle_key(key(KeyCode::Char('o')));
        app.refresh();
        let selected = app.table_state.selected().unwrap();
        assert_eq!(app.rows[selected].id, "pending");

        app.session
            .start_record(record_with_duration(
                "newest",
                "GET",
                "http://example.com/newest",
                Some(2_000),
            ))
            .unwrap();
        app.refresh();
        assert_eq!(app.rows[0].id, "newest");
        let selected = app.table_state.selected().unwrap();
        assert_eq!(app.rows[selected].id, "pending");
    }

    #[test]
    fn o_sort_applies_after_filter_and_search() {
        let mut app = app_with_durations();
        app.refresh();
        app.handle_key(key(KeyCode::Char('o')));
        app.filter_text = "method:GET !duration:<500ms".to_owned();
        app.refresh();
        assert_eq!(row_ids(&app), vec!["slow", "medium", "tie-old", "pending"]);

        app.search.text = "tie".to_owned();
        app.refresh();
        assert_eq!(row_ids(&app), vec!["tie-old"]);
    }

    #[test]
    fn f_cycles_filter_presets() {
        let mut app = app_with_two_records();
        app.refresh();
        assert_eq!(app.filter_text, "");

        app.handle_key(key(KeyCode::Char('f')));
        assert_eq!(app.filter_text, "!state:pending !status:2xx !status:3xx");
        app.handle_key(key(KeyCode::Char('f')));
        assert_eq!(app.filter_text, "state:pending");
        app.handle_key(key(KeyCode::Char('f')));
        assert_eq!(app.filter_text, "duration:>=500ms");
        app.handle_key(key(KeyCode::Char('f')));
        assert_eq!(app.filter_text, "status:4xx");
        app.handle_key(key(KeyCode::Char('f')));
        assert_eq!(app.filter_text, "status:5xx");
        app.handle_key(key(KeyCode::Char('f')));
        assert_eq!(app.filter_text, "");
    }

    #[test]
    fn record_filter_conditions_match_headers_and_bodies() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        let mut first = record("first", "POST", "http://example.com/alpha");
        first.request.headers.push(crate::record::Header {
            name: "X-Trace".to_owned(),
            value: "secret".to_owned(),
        });
        first.request.body = Some(crate::record::Body {
            data_base64: "aGVsbG8=".to_owned(),
            captured_bytes: 5,
            total_bytes: Some(5),
            truncated: false,
        });
        session.start_record(first).unwrap();
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        );

        app.filter_text = "header:x-trace body:hello".to_owned();
        app.refresh();
        assert_eq!(app.rows.len(), 1);

        app.filter_text = "body:missing".to_owned();
        app.refresh();
        assert!(app.rows.is_empty());

        app.filter_text = "!body:missing".to_owned();
        app.refresh();
        assert_eq!(app.rows.len(), 1);
    }

    #[test]
    fn export_menu_copies_response_body_headers_and_exchange() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        let mut first = record("first", "GET", "http://example.com/alpha");
        first.response = Some(crate::record::ResponseData {
            status_code: 200,
            headers: vec![crate::record::Header {
                name: "Content-Type".to_owned(),
                value: "application/json".to_owned(),
            }],
            body: Some(crate::record::Body {
                data_base64: "eyJvayI6dHJ1ZX0=".to_owned(),
                captured_bytes: 11,
                total_bytes: Some(11),
                truncated: false,
            }),
        });
        session.start_record(first).unwrap();
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        );
        app.refresh();

        app.handle_key(key(KeyCode::Char('e')));
        assert_eq!(app.export_menu, Some(0));
        assert_eq!(
            app.handle_key(key(KeyCode::Char('1'))),
            KeyAction::CopyText {
                text: "{\"ok\":true}".to_owned(),
                notice: "Copied response body".to_owned(),
            }
        );
        assert_eq!(app.export_menu, None);

        app.handle_key(key(KeyCode::Char('e')));
        app.handle_key(key(KeyCode::Down));
        assert_eq!(
            app.handle_key(key(KeyCode::Enter)),
            KeyAction::CopyText {
                text: "HTTP/1.1 200\nContent-Type: application/json\n".to_owned(),
                notice: "Copied response headers".to_owned(),
            }
        );

        app.handle_key(key(KeyCode::Char('e')));
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.export_menu, None);
    }

    #[test]
    fn saving_a_missing_body_reports_an_error_without_writing() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Char('e')));
        let action = app.handle_key(key(KeyCode::Char('5')));
        assert_eq!(action, KeyAction::Continue);
        assert!(
            app.messages
                .latest()
                .unwrap()
                .contains("Save response body failed")
        );
    }

    fn websocket_record(id: &str) -> Record {
        fn ws_body(bytes: &[u8]) -> crate::record::Body {
            use base64::Engine as _;
            crate::record::Body {
                data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                captured_bytes: bytes.len() as u64,
                total_bytes: Some(bytes.len() as u64),
                truncated: false,
            }
        }
        let mut record = record(id, "GET", "http://example.com/ws");
        record.connection_type = ConnectionType::WebSocket;
        record.websocket = Some(crate::record::WebSocketData {
            messages: vec![
                crate::record::WebSocketMessage {
                    elapsed_ms: 10,
                    direction: crate::record::WebSocketDirection::ClientToServer,
                    kind: crate::record::WebSocketMessageKind::Text,
                    payload: ws_body(b"hello"),
                    close_code: None,
                },
                crate::record::WebSocketMessage {
                    elapsed_ms: 20,
                    direction: crate::record::WebSocketDirection::ServerToClient,
                    kind: crate::record::WebSocketMessageKind::Binary,
                    payload: ws_body(&[0, 1, 2]),
                    close_code: None,
                },
                crate::record::WebSocketMessage {
                    elapsed_ms: 30,
                    direction: crate::record::WebSocketDirection::ClientToServer,
                    kind: crate::record::WebSocketMessageKind::Close,
                    payload: ws_body(b""),
                    close_code: Some(1000),
                },
            ],
            truncated: false,
        });
        record
    }

    #[test]
    fn websocket_pane_selection_filter_and_payload_copy() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        session.start_record(websocket_record("ws")).unwrap();
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        );
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        assert!(app.detail_is_websocket);
        for _ in 0..4 {
            app.handle_key(key(KeyCode::Tab));
        }
        app.refresh_detail();
        assert_eq!(app.detail_pane, DetailPane::WebSocket);
        assert!(app.detail_text.contains("WebSocket messages: 3"));

        app.handle_key(key(KeyCode::Down));
        app.refresh_detail();
        assert_eq!(app.ws_selected, Some(0));
        assert!(app.detail_text.contains("> #1"));

        app.handle_key(key(KeyCode::Down));
        app.refresh_detail();
        assert_eq!(app.ws_selected, Some(1));
        match app.handle_key(key(KeyCode::Char('p'))) {
            KeyAction::CopyText { text, notice } => {
                assert!(notice.contains("#2"));
                assert!(text.contains("00 01 02"));
            }
            other => panic!("unexpected action: {other:?}"),
        }

        app.handle_key(key(KeyCode::Char('d')));
        app.refresh_detail();
        assert_eq!(app.ws_filter, WebSocketFilter::ClientToServer);
        assert_eq!(app.ws_selected, None);
        assert!(app.detail_text.contains("2 of 3"));
        assert!(app.detail_text.contains("#1"));
        assert!(app.detail_text.contains("#3"));
        assert!(!app.detail_text.contains("#2"));

        app.handle_key(key(KeyCode::Up));
        app.refresh_detail();
        assert_eq!(app.ws_selected, Some(2));
    }

    #[test]
    fn websocket_keys_scroll_detail_when_filter_has_no_frames() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        let mut websocket = websocket_record("ws");
        websocket
            .websocket
            .as_mut()
            .unwrap()
            .messages
            .retain(|message| {
                message.direction == crate::record::WebSocketDirection::ClientToServer
            });
        session.start_record(websocket).unwrap();
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        );
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        for _ in 0..4 {
            app.handle_key(key(KeyCode::Tab));
        }
        app.ws_filter = WebSocketFilter::ServerToClient;
        app.refresh_detail();
        app.detail_scroll = 2;

        app.handle_key(key(KeyCode::Up));

        assert_eq!(app.ws_selected, None);
        assert_eq!(app.detail_scroll, 1);
    }

    fn app_with_search_records() -> App {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        for (id, url) in [
            ("upper", "http://example.com/Alpha"),
            ("lower", "http://example.com/alpha"),
            ("beta", "http://example.com/beta"),
        ] {
            session.start_record(record(id, "GET", url)).unwrap();
        }
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        );
        app.refresh();
        app
    }

    fn app_with_json_record() -> App {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        let mut record = record("json", "POST", "http://example.com/api");
        let payload = br#"{"a":1,"items":[true,{"x":"y"}]}"#;
        record.request.headers.push(Header {
            name: "Content-Type".to_owned(),
            value: "application/json".to_owned(),
        });
        record.request.body = Some(Body {
            data_base64: base64::engine::general_purpose::STANDARD.encode(payload),
            captured_bytes: payload.len() as u64,
            total_bytes: Some(payload.len() as u64),
            truncated: false,
        });
        session.start_record(record).unwrap();
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        );
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        for _ in 0..3 {
            app.handle_key(key(KeyCode::Tab));
        }
        app.refresh_detail();
        app
    }

    #[test]
    fn f_freezes_and_resumes_following_latest_records() {
        let mut app = app_with_two_records();
        app.refresh();
        assert!(app.follow_active());

        app.handle_key(key(KeyCode::Char('F')));
        assert!(!app.follow_active());
        assert_eq!(app.messages.latest().as_deref(), Some("List frozen"));

        app.session
            .start_record(record("third", "GET", "http://example.com/gamma"))
            .unwrap();
        app.refresh();
        assert_eq!(app.rows[0].id, "third");
        let selected = app.table_state.selected().unwrap();
        assert_eq!(app.rows[selected].id, "second");

        app.handle_key(key(KeyCode::Char('F')));
        assert!(app.follow_active());
        assert_eq!(app.table_state.selected(), Some(0));
        assert_eq!(app.table_state.offset(), 0);
        assert_eq!(
            app.messages.latest().as_deref(),
            Some("Following latest records")
        );

        app.session
            .start_record(record("fourth", "GET", "http://example.com/delta"))
            .unwrap();
        app.refresh();
        assert_eq!(app.rows[0].id, "fourth");
        assert_eq!(app.table_state.selected(), Some(0));

        app.handle_key(key(KeyCode::Down));
        assert!(!app.follow_active());
        app.handle_key(key(KeyCode::Char('F')));
        assert!(app.follow_active());
        assert_eq!(app.table_state.selected(), Some(0));

        app.handle_key(key(KeyCode::Char('o')));
        assert!(!app.follow_active());
        app.handle_key(key(KeyCode::Char('F')));
        assert_eq!(app.list_sort, ListSort::Newest);
        assert!(app.follow_active());
    }

    #[test]
    fn i_toggles_stats_overlay_and_scroll_controls() {
        let mut app = app_with_two_records();
        app.refresh();

        app.handle_key(key(KeyCode::Char('i')));
        assert!(app.show_stats);
        assert_eq!(app.stats_scroll, 0);
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.stats_scroll, 1);
        app.handle_key(key(KeyCode::PageDown));
        assert_eq!(app.stats_scroll, 11);
        app.handle_key(key(KeyCode::Home));
        assert_eq!(app.stats_scroll, 0);
        let action = app.handle_key(key(KeyCode::Char('q')));
        assert_eq!(action, KeyAction::Continue);
        assert!(!app.show_stats);
        assert_eq!(app.view, View::List);

        app.handle_key(key(KeyCode::Char('i')));
        app.handle_key(key(KeyCode::Esc));
        assert!(!app.show_stats);
    }

    #[test]
    fn search_history_recalls_previous_queries_with_arrows() {
        let mut app = app_with_search_records();
        let control = |code| KeyEvent::new(code, KeyModifiers::CONTROL);

        app.handle_key(key(KeyCode::Char('s')));
        for character in "alpha".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.search.text, "alpha");
        assert_eq!(app.rows.len(), 2);

        app.handle_key(key(KeyCode::Char('s')));
        app.handle_key(control(KeyCode::Char('u')));
        for character in "beta".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.search.text, "beta");
        assert_eq!(app.rows.len(), 1);
        assert_eq!(
            app.search.history_entries(),
            ["alpha".to_owned(), "beta".to_owned()]
        );

        app.handle_key(key(KeyCode::Char('s')));
        app.handle_key(control(KeyCode::Char('u')));
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.search.text, "beta");
        assert_eq!(app.rows.len(), 1);
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.search.text, "alpha");
        assert_eq!(app.rows.len(), 2);
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.search.text, "alpha");
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.search.text, "beta");
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.search.text, "");

        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.search.text, "beta");
        app.handle_key(key(KeyCode::Char('x')));
        assert_eq!(app.search.text, "betax");
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.search.text, "betax");
    }

    #[test]
    fn search_options_toggle_case_sensitive_and_regex() {
        let mut app = app_with_search_records();
        let control = |code| KeyEvent::new(code, KeyModifiers::CONTROL);

        app.search.text = "Alpha".to_owned();
        app.refresh();
        app.handle_key(key(KeyCode::Char('s')));
        assert_eq!(app.rows.len(), 2);

        app.handle_key(control(KeyCode::Char('t')));
        assert!(app.search.case_sensitive);
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.rows[0].id, "upper");
        assert!(app.search.flags_label().contains("Aa"));

        app.handle_key(control(KeyCode::Char('r')));
        assert!(app.search.regex);
        assert_eq!(app.rows.len(), 1);
        app.search.text = "alpha$".to_owned();
        app.refresh();
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.rows[0].id, "lower");

        app.handle_key(control(KeyCode::Char('t')));
        assert!(!app.search.case_sensitive);
        assert_eq!(app.rows.len(), 2);
        assert!(app.search.flags_label().contains(".*"));
        assert!(!app.search.flags_label().contains("Aa"));

        app.search.text = "(".to_owned();
        app.refresh();
        assert!(
            app.search
                .error
                .as_deref()
                .is_some_and(|error| error.contains("Invalid regex"))
        );
        assert_eq!(app.rows.len(), 3);

        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.search.text, "");
        assert!(app.search.error.is_none());
        assert_eq!(app.rows.len(), 3);
    }

    #[test]
    fn structured_json_tree_supports_navigation_and_folding() {
        let mut app = app_with_json_record();
        assert_eq!(app.detail_pane, DetailPane::Structured);
        assert!(app.detail_text.contains("> ▾ JSON tree (object, 2 keys)"));
        assert_eq!(app.structured.node_count(), 6);
        assert_eq!(app.structured.selected_path(), Some("request"));

        app.handle_key(key(KeyCode::Right));
        app.refresh_detail();
        assert_eq!(app.structured.selected_path(), Some("request/0"));
        assert!(app.detail_text.contains(">     \"a\": 1"));

        app.handle_key(key(KeyCode::Down));
        app.refresh_detail();
        assert_eq!(app.structured.selected_path(), Some("request/1"));
        assert!(app.detail_text.contains(">   ▾ \"items\": array (2 items)"));

        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        assert!(app.structured.is_collapsed("request/1"));
        assert!(app.detail_text.contains(">   ▸ \"items\": array (2 items)"));
        assert!(!app.detail_text.contains("[0]: true"));
        assert_eq!(app.structured.node_count(), 3);

        app.handle_key(key(KeyCode::Right));
        app.refresh_detail();
        assert!(!app.structured.is_collapsed("request/1"));
        assert_eq!(app.structured.selected_path(), Some("request/1"));
        app.handle_key(key(KeyCode::Right));
        app.refresh_detail();
        assert_eq!(app.structured.selected_path(), Some("request/1/0"));

        app.handle_key(key(KeyCode::Left));
        app.refresh_detail();
        assert_eq!(app.structured.selected_path(), Some("request/1"));
        app.handle_key(key(KeyCode::Left));
        app.refresh_detail();
        assert!(app.structured.is_collapsed("request/1"));
        assert_eq!(app.structured.selected_path(), Some("request/1"));

        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.detail_pane, DetailPane::WebSocket);
    }

    #[test]
    fn detail_search_respects_case_and_regex_options() {
        let mut app = app_with_json_record();
        app.search.text = "json".to_owned();
        app.search.case_sensitive = true;
        app.prepare_detail_render(80, 20);
        assert!(app.detail_match_lines().is_empty());

        app.search.case_sensitive = false;
        app.prepare_detail_render(80, 20);
        assert!(!app.detail_match_lines().is_empty());

        app.search.regex = true;
        app.search.text = "j(s)?on".to_owned();
        app.prepare_detail_render(80, 20);
        assert!(!app.detail_match_lines().is_empty());

        app.search.text = "(".to_owned();
        app.prepare_detail_render(80, 20);
        assert!(app.detail_match_lines().is_empty());
        assert!(app.search.error.is_some());
    }
}
