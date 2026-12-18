use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::TableState;

use super::detail::{self, DetailPane};
use super::search;
use crate::config::AccessMode;
use crate::record::RecordSummary;
use crate::session::{LiveSession, RuntimeMessages};
use crate::tui::filter::Filter;

/// IP 模式接入引导页显示的数据。
pub(crate) struct GuideInfo {
    pub(crate) proxy_label: String,
    pub(crate) proxy_usage: String,
    pub(crate) socks_label: Option<String>,
    pub(crate) http3_url: Option<String>,
    pub(crate) ca_url: Option<String>,
    pub(crate) qr_lines: Vec<String>,
    pub(crate) warnings: Vec<String>,
    pub(crate) ca_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    Guide,
    List,
    Detail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyAction {
    Continue,
    Quit,
}

pub(crate) struct App {
    pub(crate) mode: AccessMode,
    pub(crate) listen_label: String,
    pub(crate) session: Arc<LiveSession>,
    pub(crate) messages: RuntimeMessages,
    pub(crate) view: View,
    pub(crate) filter_text: String,
    pub(crate) filter_editing: bool,
    pub(crate) search_text: String,
    pub(crate) search_editing: bool,
    filter: Filter,
    pub(crate) rows: Vec<RecordSummary>,
    rows_revision: u64,
    rows_filter_text: String,
    rows_search_text: String,
    pub(crate) table_state: TableState,
    pub(crate) detail_id: Option<String>,
    pub(crate) detail_pane: DetailPane,
    pub(crate) detail_scroll: u16,
    detail_revision: u64,
    pub(crate) detail_text: String,
    pub(crate) detail_error: Option<String>,
    pub(crate) confirm_clear: bool,
    pub(crate) guide: Option<GuideInfo>,
    pub(crate) system_proxy_status: Option<String>,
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
        Self {
            mode,
            listen_label,
            session,
            messages,
            view,
            filter_text: String::new(),
            filter_editing: false,
            search_text: String::new(),
            search_editing: false,
            filter: Filter::default(),
            rows: Vec::new(),
            rows_revision: u64::MAX,
            rows_filter_text: String::new(),
            rows_search_text: String::new(),
            table_state: TableState::default(),
            detail_id: None,
            detail_pane: DetailPane::Overview,
            detail_scroll: 0,
            detail_revision: u64::MAX,
            detail_text: String::new(),
            detail_error: None,
            confirm_clear: false,
            guide,
            system_proxy_status,
        }
    }

    /// 在会话修订号、过滤文本或搜索文本变化时重建列表。
    ///
    /// 记录按最新在前排列，过滤和搜索后调用 `restore_selection` 尽量保持原选中项与滚动位置。
    pub(crate) fn refresh(&mut self) {
        let revision = self.session.revision();
        if revision == self.rows_revision
            && self.filter_text == self.rows_filter_text
            && self.search_text == self.rows_search_text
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
        let follow_latest = previous_offset == 0 && selected_index == Some(0);
        self.filter = Filter::parse(&self.filter_text);
        let summaries = self.session.summaries();
        let mut rows = summaries
            .into_iter()
            .rev()
            .filter(|summary| self.filter.matches(summary))
            .collect::<Vec<_>>();
        let search_text = self.search_text.trim();
        if !search_text.is_empty() {
            rows.retain(|summary| {
                self.session
                    .record(&summary.id)
                    .is_some_and(|record| search::record_matches(&record, search_text))
            });
        }
        self.rows = rows;
        self.rows_revision = revision;
        self.rows_filter_text = self.filter_text.clone();
        self.rows_search_text = self.search_text.clone();
        self.restore_selection(
            selected_id.as_deref(),
            top_id.as_deref(),
            previous_offset,
            follow_latest,
        );
    }

    /// 在详情视图中按会话修订号重新渲染当前记录的当前面板。
    ///
    /// 若记录或 ID 已不存在，则清空详情并返回列表视图。
    pub(crate) fn refresh_detail(&mut self) {
        if self.view != View::Detail {
            return;
        }
        let revision = self.session.revision();
        if revision == self.detail_revision {
            return;
        }
        let Some(id) = self.detail_id.clone() else {
            self.view = View::List;
            return;
        };
        let Some(record) = self.session.record(&id) else {
            self.detail_id = None;
            self.detail_text.clear();
            self.view = View::List;
            return;
        };
        let mut bytes = Vec::new();
        match detail::write_pane(&mut bytes, &record, self.detail_pane) {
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
        self.detail_revision = revision;
    }

    pub(crate) fn filter_label(&self) -> String {
        if self.filter.is_empty() {
            "<none>".to_owned()
        } else {
            self.filter_text.clone()
        }
    }

    /// 处理一次按键事件。
    ///
    /// 优先响应 Ctrl-C、清空确认、搜索/过滤编辑状态和全局快捷键，再按当前视图分发。
    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> KeyAction {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return KeyAction::Quit;
        }

        if self.confirm_clear {
            return self.handle_clear_confirmation(key);
        }
        if self.search_editing {
            self.handle_search_input(key);
            return KeyAction::Continue;
        }
        if self.filter_editing {
            self.handle_filter_input(key);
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
            self.search_editing = true;
            return KeyAction::Continue;
        }

        match self.view {
            View::Guide => self.handle_guide_key(key),
            View::List => self.handle_list_key(key),
            View::Detail => self.handle_detail_key(key),
        }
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
            KeyCode::Char('q') if !self.filter_editing => KeyAction::Quit,
            _ => KeyAction::Continue,
        }
    }

    /// 在过滤输入状态下处理单次按键：更新过滤文本，Enter 结束编辑，Esc 清空并结束编辑。
    fn handle_filter_input(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => {
                self.filter_editing = false;
            }
            KeyCode::Esc => {
                self.filter_text.clear();
                self.filter_editing = false;
            }
            KeyCode::Backspace => {
                self.filter_text.pop();
            }
            KeyCode::Char(character)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.filter_text.push(character);
            }
            _ => {}
        }
    }

    /// 在搜索输入状态下处理单次按键：更新搜索文本，Enter 或 Esc 结束编辑并刷新列表。
    ///
    /// 处于详情视图时，Enter 会跳到首个匹配行，Esc 会重置滚动位置。
    fn handle_search_input(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => {
                self.search_editing = false;
                if self.view == View::Detail {
                    self.jump_to_first_detail_match();
                }
                self.refresh();
            }
            KeyCode::Esc => {
                self.search_text.clear();
                self.search_editing = false;
                if self.view == View::Detail {
                    self.detail_scroll = 0;
                }
                self.refresh();
            }
            KeyCode::Backspace => {
                self.search_text.pop();
            }
            KeyCode::Char(character)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.search_text.push(character);
            }
            _ => {}
        }
    }

    fn detail_match_lines(&self) -> Vec<usize> {
        let needle = self.search_text.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        self.detail_text
            .lines()
            .enumerate()
            .filter_map(|(index, line)| {
                line.to_ascii_lowercase().contains(&needle).then_some(index)
            })
            .collect()
    }

    fn jump_to_first_detail_match(&mut self) {
        let matches = self.detail_match_lines();
        if let Some(line) = matches.first().copied() {
            self.detail_scroll = line.min(u16::MAX as usize) as u16;
        }
    }

    /// 在详情文本中按当前搜索词向前或向后跳到相邻匹配行，到达边界时环绕。
    fn jump_detail_match(&mut self, forward: bool) {
        let matches = self.detail_match_lines();
        if matches.is_empty() {
            return;
        }
        let current = self.detail_scroll as usize;
        let target = if forward {
            matches
                .iter()
                .find(|&&line| line > current)
                .copied()
                .unwrap_or(matches[0])
        } else {
            matches
                .iter()
                .rev()
                .find(|&&line| line < current)
                .copied()
                .unwrap_or(matches[matches.len() - 1])
        };
        self.detail_scroll = target.min(u16::MAX as usize) as u16;
    }

    fn handle_guide_key(&mut self, key: KeyEvent) -> KeyAction {
        match key.code {
            KeyCode::Enter => {
                self.view = View::List;
            }
            KeyCode::Char('r') => self.toggle_recording(),
            KeyCode::Char('x') => self.confirm_clear = true,
            KeyCode::Char('/') => {
                self.view = View::List;
                self.filter_editing = true;
            }
            _ => {}
        }
        KeyAction::Continue
    }

    fn handle_list_key(&mut self, key: KeyEvent) -> KeyAction {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::PageUp => self.move_selection(-10),
            KeyCode::PageDown => self.move_selection(10),
            KeyCode::Enter => self.open_detail(),
            KeyCode::Char('r') => self.toggle_recording(),
            KeyCode::Char('x') => self.confirm_clear = true,
            KeyCode::Char('/') => self.filter_editing = true,
            KeyCode::Esc => {
                self.search_text.clear();
                self.search_editing = false;
            }
            _ => {}
        }
        KeyAction::Continue
    }

    /// 处理详情视图的按键：切换面板、滚动详情、跳转搜索匹配，并支持录音开关、
    /// 清空确认以及返回列表后进入过滤编辑。
    fn handle_detail_key(&mut self, key: KeyEvent) -> KeyAction {
        match key.code {
            KeyCode::Esc => self.return_to_list(),
            KeyCode::Tab => self.switch_detail_pane(true),
            KeyCode::BackTab => self.switch_detail_pane(false),
            KeyCode::Right | KeyCode::Char('l') => self.switch_detail_pane(true),
            KeyCode::Left | KeyCode::Char('h') => self.switch_detail_pane(false),
            KeyCode::Up | KeyCode::Char('k') => self.scroll_detail(-1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll_detail(1),
            KeyCode::Char('n') => self.jump_detail_match(true),
            KeyCode::Char('N') => self.jump_detail_match(false),
            KeyCode::PageUp => self.scroll_detail(-10),
            KeyCode::PageDown => self.scroll_detail(10),
            KeyCode::Char('r') => self.toggle_recording(),
            KeyCode::Char('x') => self.confirm_clear = true,
            KeyCode::Char('/') => {
                self.return_to_list();
                self.filter_editing = true;
            }
            _ => {}
        }
        KeyAction::Continue
    }

    fn switch_detail_pane(&mut self, forward: bool) {
        self.detail_pane = if forward {
            self.detail_pane.next()
        } else {
            self.detail_pane.previous()
        };
        self.detail_scroll = 0;
        self.detail_revision = u64::MAX;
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
        let max = self
            .detail_text
            .lines()
            .count()
            .saturating_sub(1)
            .min(u16::MAX as usize) as u16;
        self.detail_scroll = if delta < 0 {
            self.detail_scroll
                .saturating_sub(delta.unsigned_abs() as u16)
        } else {
            self.detail_scroll.saturating_add(delta as u16).min(max)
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
        self.detail_text.clear();
        self.detail_error = None;
        self.detail_revision = u64::MAX;
        self.view = View::Detail;
    }

    fn return_to_list(&mut self) {
        self.view = View::List;
        self.detail_id = None;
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
        self.detail_id = None;
        self.detail_scroll = 0;
        self.detail_revision = u64::MAX;
        self.detail_text.clear();
        self.detail_error = None;
        if self.view == View::Detail {
            self.view = View::List;
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyModifiers;

    use super::*;
    use crate::record::{ConnectionType, Direction, Record, RecordState, RequestData, Timing};
    use crate::session::RuntimeMessages;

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
            "127.0.0.1:28602".to_owned(),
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
        assert!(app.search_editing);
        for character in "alpha".chars() {
            app.handle_key(key(KeyCode::Char(character)));
        }
        app.handle_key(key(KeyCode::Enter));

        assert!(!app.search_editing);
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.rows[0].id, "first");

        app.handle_key(key(KeyCode::Char('s')));
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.search_text, "");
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

        assert!(!app.search_editing);
        let line = app
            .detail_text
            .lines()
            .position(|line| line.contains("Timeline"))
            .unwrap();
        assert_eq!(app.detail_scroll as usize, line);
    }

    #[test]
    fn detail_search_next_and_previous_walk_through_matching_lines() {
        let mut app = app_with_two_records();
        app.refresh();
        app.handle_key(key(KeyCode::Enter));
        app.refresh_detail();
        app.search_text = "HTTP".to_owned();
        let matches = app.detail_match_lines();
        assert!(matches.len() > 1);

        app.detail_scroll = matches[0] as u16;
        app.handle_key(key(KeyCode::Char('n')));
        assert_eq!(app.detail_scroll as usize, matches[1]);
        app.handle_key(key(KeyCode::Char('N')));
        assert_eq!(app.detail_scroll as usize, matches[0]);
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
}
