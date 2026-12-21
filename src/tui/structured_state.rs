use std::collections::HashSet;

use crate::record::{BodyError, Record};

use super::structured::{StructuredDocument, StructuredNode};

struct CachedStructuredDoc {
    fingerprint: u64,
    document: StructuredDocument,
}

/// Structured 面板的文档缓存、折叠集合与树节点选中状态。
#[derive(Default)]
pub(crate) struct StructuredState {
    selected: Option<String>,
    collapsed: HashSet<String>,
    nodes: Vec<StructuredNode>,
    state_version: u64,
    scroll_to_selected: bool,
    document: Option<CachedStructuredDoc>,
}

impl StructuredState {
    /// 清空当前记录的文档、折叠与选中状态。
    pub(crate) fn reset(&mut self) {
        self.selected = None;
        self.collapsed.clear();
        self.nodes.clear();
        self.state_version = self.state_version.wrapping_add(1);
        self.scroll_to_selected = false;
        self.document = None;
    }

    /// 返回影响渲染指纹的状态版本号；折叠或选中变化时递增。
    pub(crate) fn state_version(&self) -> u64 {
        self.state_version
    }

    /// 当前是否存在可见的 JSON 树节点。
    pub(crate) fn has_nodes(&self) -> bool {
        !self.nodes.is_empty()
    }

    /// 按记录指纹复用或重建文档，渲染当前折叠/选中状态并返回文本。
    ///
    /// 选中路径失效（例如记录更新后节点消失）时自动回退到首个可见节点。
    pub(crate) fn render(
        &mut self,
        record: &Record,
        record_fingerprint: u64,
    ) -> Result<String, BodyError> {
        let stale = !matches!(
            &self.document,
            Some(cache) if cache.fingerprint == record_fingerprint
        );
        if stale {
            match StructuredDocument::build(record) {
                Ok(document) => {
                    self.document = Some(CachedStructuredDoc {
                        fingerprint: record_fingerprint,
                        document,
                    });
                }
                Err(error) => {
                    self.document = None;
                    self.nodes.clear();
                    return Err(error);
                }
            }
        }
        let Some(cache) = self.document.as_ref() else {
            return Ok(String::new());
        };
        let mut rendered = cache
            .document
            .render(&self.collapsed, self.selected.as_deref());
        let needs_reselect = self
            .selected
            .as_deref()
            .is_none_or(|path| !rendered.nodes.iter().any(|node| node.path == path));
        if needs_reselect {
            let selected = rendered.nodes.first().map(|node| node.path.clone());
            let Some(cache) = self.document.as_ref() else {
                return Ok(String::new());
            };
            rendered = cache.document.render(&self.collapsed, selected.as_deref());
            self.selected = selected;
        }
        self.nodes = rendered.nodes;
        Ok(rendered.text)
    }

    /// 请求下一次详情渲染时把选中节点滚动到可见范围。
    pub(crate) fn mark_scroll_to_selected(&mut self) {
        self.scroll_to_selected = true;
    }

    /// 取出待滚动的选中节点逻辑行号；无选中节点时返回 `None`。
    pub(crate) fn take_scroll_target(&mut self) -> Option<usize> {
        if !self.scroll_to_selected {
            return None;
        }
        self.scroll_to_selected = false;
        let selected = self.selected.as_deref()?;
        self.nodes
            .iter()
            .find(|node| node.path == selected)
            .map(|node| node.line)
    }

    /// 在可见节点间上下移动选中项；位置变化时返回 `true`。
    pub(crate) fn move_selection(&mut self, delta: isize) -> bool {
        let len = self.nodes.len();
        if len == 0 {
            return false;
        }
        let current = self.selected_index();
        let next = match current {
            Some(index) => (index as isize + delta).clamp(0, (len - 1) as isize) as usize,
            None if delta < 0 => len - 1,
            None => 0,
        };
        if current == Some(next) {
            return false;
        }
        self.selected = Some(self.nodes[next].path.clone());
        self.touch();
        true
    }

    /// 折叠或展开当前选中的容器节点；非容器返回 `false`。
    pub(crate) fn toggle_selected(&mut self) -> bool {
        let Some(index) = self.selected_index() else {
            return false;
        };
        if !self.nodes[index].collapsible {
            return false;
        }
        let path = self.nodes[index].path.clone();
        if !self.collapsed.remove(&path) {
            self.collapsed.insert(path);
        }
        self.touch();
        true
    }

    /// 折叠当前展开的容器，或移动到父节点；状态变化时返回 `true`。
    pub(crate) fn collapse_or_parent(&mut self) -> bool {
        let Some(index) = self.selected_index() else {
            return false;
        };
        let collapsible = self.nodes[index].collapsible;
        let path = self.nodes[index].path.clone();
        let parent = self.nodes[index].parent;
        if collapsible && !self.collapsed.contains(&path) {
            self.collapsed.insert(path);
            self.touch();
            return true;
        }
        if let Some(parent) = parent
            && let Some(parent_node) = self.nodes.get(parent)
        {
            let parent_path = parent_node.path.clone();
            if self.selected.as_deref() != Some(parent_path.as_str()) {
                self.selected = Some(parent_path);
                self.touch();
                return true;
            }
        }
        false
    }

    /// 展开当前折叠的容器，或移动到首个可见子节点；状态变化时返回 `true`。
    pub(crate) fn expand_or_child(&mut self) -> bool {
        let Some(index) = self.selected_index() else {
            return false;
        };
        let collapsible = self.nodes[index].collapsible;
        let path = self.nodes[index].path.clone();
        if collapsible && self.collapsed.contains(&path) {
            self.collapsed.remove(&path);
            self.touch();
            return true;
        }
        if collapsible
            && let Some(child) = self.nodes.get(index + 1)
            && child.parent == Some(index)
        {
            let child_path = child.path.clone();
            self.selected = Some(child_path);
            self.touch();
            return true;
        }
        false
    }

    fn selected_index(&self) -> Option<usize> {
        let path = self.selected.as_deref()?;
        self.nodes.iter().position(|node| node.path == path)
    }

    fn touch(&mut self) {
        self.state_version = self.state_version.wrapping_add(1);
        self.scroll_to_selected = true;
    }

    /// 返回当前选中的节点路径。
    #[cfg(test)]
    pub(crate) fn selected_path(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// 判断指定路径的节点是否处于折叠状态。
    #[cfg(test)]
    pub(crate) fn is_collapsed(&self, path: &str) -> bool {
        self.collapsed.contains(path)
    }

    /// 返回当前可见 JSON 树节点数量。
    #[cfg(test)]
    pub(crate) fn node_count(&self) -> usize {
        self.nodes.len()
    }
}
