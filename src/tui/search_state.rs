use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::input::{
    delete_char_at, delete_char_before, delete_word_before, insert_at, insert_char_at,
};
use super::search::SearchOptions;

/// 搜索输入按键处理后的后续动作，由 `App` 执行刷新、跳转或滚动重置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SearchInputAction {
    /// 仅编辑文本；等待下一次绘制刷新结果。
    Edited,
    /// 选项或历史召回发生变化，需要立即刷新。
    Refresh,
    /// 按下 Enter 应用搜索。
    Apply,
    /// 按下 Esc 清空搜索。
    Clear,
}

/// 搜索文本、编辑光标、选项、错误与历史记录状态。
#[derive(Default)]
pub(crate) struct SearchState {
    /// 当前搜索文本。
    pub(crate) text: String,
    /// 字符光标位置。
    pub(crate) cursor: usize,
    /// 是否处于搜索输入状态。
    pub(crate) editing: bool,
    /// 是否区分大小写。
    pub(crate) case_sensitive: bool,
    /// 是否使用正则表达式。
    pub(crate) regex: bool,
    /// 无效正则等搜索错误说明。
    pub(crate) error: Option<String>,
    history: Vec<String>,
    history_index: Option<usize>,
    history_draft: String,
}

impl SearchState {
    /// 返回当前搜索选项。
    pub(crate) fn options(&self) -> SearchOptions {
        SearchOptions {
            case_sensitive: self.case_sensitive,
            regex: self.regex,
        }
    }

    /// 返回搜索选项的简短标记，用于状态栏和搜索输入提示。
    pub(crate) const fn flags_label(&self) -> &'static str {
        match (self.case_sensitive, self.regex) {
            (false, false) => "",
            (true, false) => " [Aa]",
            (false, true) => " [.*]",
            (true, true) => " [Aa .*]",
        }
    }

    /// 进入搜索编辑状态，并把光标放到已有文本末尾并保存草稿。
    pub(crate) fn begin_edit(&mut self) {
        self.editing = true;
        self.cursor = self.text.chars().count();
        self.history_index = None;
        self.history_draft = self.text.clone();
    }

    /// 在光标位置插入已清理的粘贴文本。
    pub(crate) fn insert_text(&mut self, text: &str) {
        self.history_index = None;
        insert_at(&mut self.text, &mut self.cursor, text);
    }

    /// 清空搜索文本并退出编辑状态。
    pub(crate) fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.editing = false;
        self.history_index = None;
        self.history_draft.clear();
        self.error = None;
    }

    /// 处理搜索输入状态下的单次按键，返回调用方需要执行的后续动作。
    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> SearchInputAction {
        match key.code {
            KeyCode::Enter => {
                self.editing = false;
                self.record_history();
                SearchInputAction::Apply
            }
            KeyCode::Esc => {
                self.clear();
                SearchInputAction::Clear
            }
            KeyCode::Up => {
                self.recall_history(true);
                SearchInputAction::Refresh
            }
            KeyCode::Down => {
                self.recall_history(false);
                SearchInputAction::Refresh
            }
            KeyCode::Backspace => {
                self.history_index = None;
                delete_char_before(&mut self.text, &mut self.cursor);
                SearchInputAction::Edited
            }
            KeyCode::Delete => {
                self.history_index = None;
                delete_char_at(&mut self.text, &mut self.cursor);
                SearchInputAction::Edited
            }
            KeyCode::Left => {
                self.cursor = self.cursor.saturating_sub(1);
                SearchInputAction::Edited
            }
            KeyCode::Right => {
                self.cursor = (self.cursor + 1).min(self.text.chars().count());
                SearchInputAction::Edited
            }
            KeyCode::Home => {
                self.cursor = 0;
                SearchInputAction::Edited
            }
            KeyCode::End => {
                self.cursor = self.text.chars().count();
                SearchInputAction::Edited
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.history_index = None;
                self.text.clear();
                self.cursor = 0;
                SearchInputAction::Edited
            }
            KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.history_index = None;
                delete_word_before(&mut self.text, &mut self.cursor);
                SearchInputAction::Edited
            }
            KeyCode::Char('t') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.case_sensitive = !self.case_sensitive;
                SearchInputAction::Refresh
            }
            KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.regex = !self.regex;
                SearchInputAction::Refresh
            }
            KeyCode::Char(character)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.history_index = None;
                insert_char_at(&mut self.text, &mut self.cursor, character);
                SearchInputAction::Edited
            }
            _ => SearchInputAction::Edited,
        }
    }

    fn record_history(&mut self) {
        let query = self.text.trim().to_owned();
        if query.is_empty() {
            return;
        }
        self.history.retain(|entry| entry != &query);
        self.history.push(query);
        if self.history.len() > 100 {
            self.history.remove(0);
        }
        self.history_index = None;
    }

    fn recall_history(&mut self, older: bool) {
        if self.history.is_empty() {
            return;
        }
        if older {
            let index = match self.history_index {
                Some(index) => index.saturating_sub(1),
                None => {
                    self.history_draft = self.text.clone();
                    self.history.len() - 1
                }
            };
            self.history_index = Some(index);
            self.text = self.history[index].clone();
        } else {
            let Some(index) = self.history_index else {
                return;
            };
            if index + 1 < self.history.len() {
                let next = index + 1;
                self.history_index = Some(next);
                self.text = self.history[next].clone();
            } else {
                self.history_index = None;
                self.text = std::mem::take(&mut self.history_draft);
            }
        }
        self.cursor = self.text.chars().count();
    }

    /// 返回当前搜索历史条目，供测试断言。
    #[cfg(test)]
    pub(crate) fn history_entries(&self) -> &[String] {
        &self.history
    }
}
