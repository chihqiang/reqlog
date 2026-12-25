/// 针对单个会话文件的后台自动保存写入器。
pub mod autosave;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::record::{Record, RecordSummary};

/// 发送给后台自动保存写入器的命令。
#[derive(Debug)]
pub enum AutosaveCommand {
    /// 追加一条完整记录快照。
    Append(Box<Record>),
    /// 用仅含头部的文件替换会话文件。
    Reset,
    /// 刷新并停止后台写入器。
    Shutdown,
}

/// 共享的有界运行时诊断日志，用于在 TUI 中显示。
#[derive(Debug, Clone, Default)]
pub struct RuntimeMessages {
    inner: Arc<Mutex<RuntimeMessageLog>>,
}

#[derive(Debug)]
struct RuntimeMessageLog {
    messages: Vec<(u64, String)>,
    next_sequence: u64,
    revision: u64,
}

impl Default for RuntimeMessageLog {
    fn default() -> Self {
        Self {
            messages: Vec::new(),
            next_sequence: 1,
            revision: 0,
        }
    }
}

impl RuntimeMessages {
    /// 创建空的消息日志。
    pub fn new() -> Self {
        Self::default()
    }

    /// 添加一条消息，仅保留最近的条目；连续重复的消息不会重复追加。
    pub fn push(&self, message: impl Into<String>) {
        let message = message.into();
        let mut log = lock(&self.inner);
        if log
            .messages
            .last()
            .is_some_and(|(_, existing)| existing == &message)
        {
            return;
        }
        let sequence = log.next_sequence;
        log.next_sequence = log.next_sequence.wrapping_add(1);
        log.messages.push((sequence, message));
        if log.messages.len() > 64 {
            let excess = log.messages.len() - 64;
            log.messages.drain(..excess);
        }
        log.revision = log.revision.wrapping_add(1);
    }

    /// 返回最新的诊断消息。
    pub fn latest(&self) -> Option<String> {
        lock(&self.inner)
            .messages
            .last()
            .map(|(_, message)| message.clone())
    }

    /// 返回最多最近 `count` 条诊断消息，最旧的在前。
    pub fn recent(&self, count: usize) -> Vec<String> {
        let log = lock(&self.inner);
        let start = log.messages.len().saturating_sub(count);
        log.messages[start..]
            .iter()
            .map(|(_, message)| message.clone())
            .collect()
    }

    /// 返回序号大于 `after_sequence` 的消息及其序号，最旧的在前。
    ///
    /// 消息日志只保留最近 64 条，较早的消息可能已经不存在。
    pub fn since(&self, after_sequence: u64) -> Vec<(u64, String)> {
        let log = lock(&self.inner);
        log.messages
            .iter()
            .filter(|(sequence, _)| *sequence > after_sequence)
            .cloned()
            .collect()
    }

    /// 返回消息日志的修订号，仅在添加消息时变化。
    pub fn revision(&self) -> u64 {
        lock(&self.inner).revision
    }
}

/// 在一个会话代次内标识一条记录的令牌。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordToken {
    id: String,
    generation: u64,
}

impl RecordToken {
    /// 返回记录 ID。
    pub fn id(&self) -> &str {
        &self.id
    }
}

struct SessionInner {
    order: VecDeque<String>,
    records: HashMap<String, Arc<Record>>,
    summaries: HashMap<String, Arc<RecordSummary>>,
    record_revisions: HashMap<String, u64>,
    generation: u64,
    revision: u64,
    memory_bytes: u64,
}

/// 某个访问模式的内存当前会话。
pub struct LiveSession {
    inner: Mutex<SessionInner>,
    recording: AtomicBool,
    writer: Option<SyncSender<AutosaveCommand>>,
    messages: RuntimeMessages,
    max_records: usize,
    max_memory_bytes: u64,
}

impl LiveSession {
    /// 创建空会话。
    pub fn new(
        max_records: u64,
        max_memory_bytes: u64,
        recording: bool,
        writer: Option<SyncSender<AutosaveCommand>>,
        messages: RuntimeMessages,
    ) -> Self {
        Self {
            inner: Mutex::new(SessionInner {
                order: VecDeque::new(),
                records: HashMap::new(),
                summaries: HashMap::new(),
                record_revisions: HashMap::new(),
                generation: 0,
                revision: 0,
                memory_bytes: 0,
            }),
            recording: AtomicBool::new(recording),
            writer,
            messages,
            max_records: (max_records as usize).max(1),
            max_memory_bytes: max_memory_bytes.max(1),
        }
    }

    /// 从恢复的记录创建会话。
    pub fn from_records(
        records: Vec<Record>,
        max_records: u64,
        max_memory_bytes: u64,
        writer: Option<SyncSender<AutosaveCommand>>,
        messages: RuntimeMessages,
    ) -> Self {
        let session = Self::new(max_records, max_memory_bytes, false, writer, messages);
        let start = records.len().saturating_sub(session.max_records);
        {
            let mut inner = lock(&session.inner);
            for record in records.into_iter().skip(start) {
                let record = Arc::new(record);
                inner.memory_bytes = inner
                    .memory_bytes
                    .saturating_add(record_body_bytes(&record));
                inner.order.push_back(record.id.clone());
                inner.record_revisions.insert(record.id.clone(), 1);
                inner
                    .summaries
                    .insert(record.id.clone(), Arc::new(record.summary()));
                inner.records.insert(record.id.clone(), record);
            }
            trim_body_memory(&mut inner, session.max_memory_bytes);
            inner.revision = inner.revision.wrapping_add(1);
        }
        session
    }

    /// 返回是否正在捕获新记录。
    pub fn recording(&self) -> bool {
        self.recording.load(Ordering::Acquire)
    }

    /// 开始或暂停捕获新记录。
    pub fn set_recording(&self, recording: bool) {
        self.recording.store(recording, Ordering::Release);
    }

    /// 插入一条待处理记录并返回更新令牌。
    pub fn start_record(&self, record: Record) -> Option<RecordToken> {
        if !self.recording() {
            return None;
        }
        self.insert_record(record)
    }

    /// 插入一条待处理记录并返回更新令牌，即使录制已暂停也会写入会话。
    ///
    /// 用于重放等由用户显式触发的操作，新记录仍会进入自动保存队列。
    pub fn start_record_forced(&self, record: Record) -> Option<RecordToken> {
        self.insert_record(record)
    }

    fn insert_record(&self, record: Record) -> Option<RecordToken> {
        let id = record.id.clone();
        let (token, send_failed, duplicate) = {
            let mut inner = lock(&self.inner);
            if inner.records.contains_key(&id) {
                (None, false, true)
            } else {
                let token = RecordToken {
                    id: id.clone(),
                    generation: inner.generation,
                };
                let snapshot = self.writer.as_ref().map(|_| record.clone());
                let summary = record.summary();
                inner.order.push_back(id.clone());
                inner.memory_bytes = inner
                    .memory_bytes
                    .saturating_add(record_body_bytes(&record));
                inner.records.insert(id.clone(), Arc::new(record));
                inner.summaries.insert(id.clone(), Arc::new(summary));
                if inner.order.len() > self.max_records
                    && let Some(oldest) = inner.order.pop_front()
                {
                    inner.record_revisions.remove(&oldest);
                    inner.summaries.remove(&oldest);
                    if let Some(removed) = inner.records.remove(&oldest) {
                        inner.memory_bytes = inner
                            .memory_bytes
                            .saturating_sub(record_body_bytes(&removed));
                    }
                }
                trim_body_memory(&mut inner, self.max_memory_bytes);
                inner.revision = inner.revision.wrapping_add(1);
                let revision = inner.revision;
                inner.record_revisions.insert(id.clone(), revision);
                let send_failed = snapshot.is_some_and(|snapshot| {
                    !enqueue(&self.writer, AutosaveCommand::Append(Box::new(snapshot)))
                });
                (Some(token), send_failed, false)
            }
        };

        if duplicate {
            self.messages
                .push(format!("Skipping duplicate record ID {id}"));
            return None;
        }
        if send_failed {
            self.messages
                .push("Auto-save queue is full or closed; a record snapshot was not queued");
        }
        token
    }

    /// 更新记录但不写入快照。
    pub fn update_record<F>(&self, token: &RecordToken, update: F) -> bool
    where
        F: FnOnce(&mut Record),
    {
        let mut inner = lock(&self.inner);
        if inner.generation != token.generation {
            return false;
        }
        let Some(record) = inner.records.get_mut(&token.id) else {
            return false;
        };
        let record = Arc::make_mut(record);
        let before = record_body_bytes(record);
        update(record);
        let after = record_body_bytes(record);
        inner.memory_bytes = inner
            .memory_bytes
            .saturating_sub(before)
            .saturating_add(after);
        trim_body_memory(&mut inner, self.max_memory_bytes);
        inner.revision = inner.revision.wrapping_add(1);
        let revision = inner.revision;
        if let Some(record_revision) = inner.record_revisions.get_mut(&token.id) {
            *record_revision = revision;
        }
        update_summary(&mut inner, &token.id);
        true
    }

    /// 更新记录并将其最新快照追加到自动保存。
    pub fn commit_record<F>(&self, token: &RecordToken, update: F) -> bool
    where
        F: FnOnce(&mut Record),
    {
        let (updated, send_failed) = {
            let mut inner = lock(&self.inner);
            if inner.generation != token.generation {
                return false;
            }
            let Some(record) = inner.records.get_mut(&token.id) else {
                return false;
            };
            let record = Arc::make_mut(record);
            let before = record_body_bytes(record);
            update(record);
            let after = record_body_bytes(record);
            let snapshot = self.writer.as_ref().map(|_| record.clone());
            inner.memory_bytes = inner
                .memory_bytes
                .saturating_sub(before)
                .saturating_add(after);
            trim_body_memory(&mut inner, self.max_memory_bytes);
            inner.revision = inner.revision.wrapping_add(1);
            let revision = inner.revision;
            if let Some(record_revision) = inner.record_revisions.get_mut(&token.id) {
                *record_revision = revision;
            }
            update_summary(&mut inner, &token.id);
            (
                true,
                snapshot.is_some_and(|snapshot| {
                    !enqueue(&self.writer, AutosaveCommand::Append(Box::new(snapshot)))
                }),
            )
        };
        if send_failed {
            self.messages
                .push("Auto-save queue is full or closed; a record snapshot was not queued");
        }
        updated
    }

    /// 追加记录的当前快照而不修改记录。
    pub fn snapshot_record(&self, token: &RecordToken) -> bool {
        let (found, send_failed) = {
            let inner = lock(&self.inner);
            if inner.generation != token.generation {
                return false;
            }
            let Some(record) = inner.records.get(&token.id) else {
                return false;
            };
            let snapshot = self.writer.as_ref().map(|_| (**record).clone());
            (
                true,
                snapshot.is_some_and(|snapshot| {
                    !enqueue(&self.writer, AutosaveCommand::Append(Box::new(snapshot)))
                }),
            )
        };
        if send_failed {
            self.messages
                .push("Auto-save queue is full or closed; a record snapshot was not queued");
        }
        found
    }

    /// 清空会话并使所有在途记录令牌失效。
    pub fn clear(&self) {
        let send_failed = {
            let mut inner = lock(&self.inner);
            inner.order.clear();
            inner.records.clear();
            inner.summaries.clear();
            inner.record_revisions.clear();
            inner.memory_bytes = 0;
            inner.generation = inner.generation.wrapping_add(1);
            inner.revision = inner.revision.wrapping_add(1);
            !enqueue(&self.writer, AutosaveCommand::Reset)
        };
        if send_failed {
            self.messages
                .push("Auto-save queue is full or closed; the session clear was not queued");
        }
    }

    /// 清空内存中的控制台列表，但不重置自动保存文件。
    ///
    /// 在途记录令牌会失效，但写入器保留现有
    /// 会话文件，因此新快照会追加在旧快照之后。
    pub fn clear_console(&self) {
        let mut inner = lock(&self.inner);
        inner.order.clear();
        inner.records.clear();
        inner.summaries.clear();
        inner.record_revisions.clear();
        inner.memory_bytes = 0;
        inner.generation = inner.generation.wrapping_add(1);
        inner.revision = inner.revision.wrapping_add(1);
    }

    /// 按记录首次出现的顺序返回摘要副本。
    pub fn summaries(&self) -> Vec<RecordSummary> {
        let inner = lock(&self.inner);
        inner
            .order
            .iter()
            .filter_map(|id| inner.summaries.get(id).map(|summary| (**summary).clone()))
            .collect()
    }

    /// 按记录首次出现的顺序返回共享的摘要快照。
    pub fn shared_summaries(&self) -> Vec<Arc<RecordSummary>> {
        let inner = lock(&self.inner);
        inner
            .order
            .iter()
            .filter_map(|id| inner.summaries.get(id).cloned())
            .collect()
    }

    /// 按记录首次出现的顺序返回共享摘要及其记录修订号，供列表刷新一次加锁获取。
    pub fn shared_summaries_with_revisions(&self) -> Vec<(Arc<RecordSummary>, u64)> {
        let inner = lock(&self.inner);
        inner
            .order
            .iter()
            .filter_map(|id| {
                let summary = inner.summaries.get(id)?;
                let revision = inner.record_revisions.get(id).copied().unwrap_or(0);
                Some((Arc::clone(summary), revision))
            })
            .collect()
    }

    /// 返回一条记录的共享快照。
    pub fn record(&self, id: &str) -> Option<Arc<Record>> {
        lock(&self.inner).records.get(id).cloned()
    }

    /// 返回会话中的记录数。
    pub fn len(&self) -> usize {
        lock(&self.inner).records.len()
    }

    /// 返回会话是否为空。
    pub fn is_empty(&self) -> bool {
        lock(&self.inner).records.is_empty()
    }

    /// 返回单调递增的修订号，用于检测变更。
    pub fn revision(&self) -> u64 {
        lock(&self.inner).revision
    }

    /// 返回指定记录最近一次变更的修订号；记录不存在时返回 `None`。
    pub fn record_revision(&self, id: &str) -> Option<u64> {
        lock(&self.inner).record_revisions.get(id).copied()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn enqueue(writer: &Option<SyncSender<AutosaveCommand>>, command: AutosaveCommand) -> bool {
    match writer {
        Some(sender) => match sender.try_send(command) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => false,
        },
        None => true,
    }
}

/// 计算一条记录占用的已捕获正文总字节数，包含请求、响应和 WebSocket 消息负载。
fn record_body_bytes(record: &Record) -> u64 {
    let request = record
        .request
        .body
        .as_ref()
        .map_or(0, |body| body.captured_bytes);
    let response = record
        .response
        .as_ref()
        .and_then(|response| response.body.as_ref())
        .map_or(0, |body| body.captured_bytes);
    let websocket = record.websocket.as_ref().map_or(0, |websocket| {
        websocket
            .messages
            .iter()
            .map(|message| message.payload.captured_bytes)
            .fold(0_u64, u64::saturating_add)
    });
    request.saturating_add(response).saturating_add(websocket)
}

/// 重新计算指定记录的摘要缓存。
fn update_summary(inner: &mut SessionInner, id: &str) {
    if let Some(summary) = inner.records.get(id).map(|record| record.summary()) {
        inner.summaries.insert(id.to_owned(), Arc::new(summary));
    }
}

/// 当内存中的正文总量超过 `limit` 时，按最早出现的记录顺序依次丢弃请求、响应与 WebSocket 正文，
/// 使占用量回落到限额内。
fn trim_body_memory(inner: &mut SessionInner, limit: u64) {
    if inner.memory_bytes <= limit {
        return;
    }
    let mut remaining = inner.memory_bytes;
    for id in &inner.order {
        if remaining <= limit {
            break;
        }
        let (before, summary) = {
            let Some(record) = inner.records.get_mut(id) else {
                continue;
            };
            let record = Arc::make_mut(record);
            let before = record_body_bytes(record);
            if before == 0 {
                continue;
            }
            record.request.body = None;
            if let Some(response) = &mut record.response {
                response.body = None;
            }
            record.websocket = None;
            (before, record.summary())
        };
        if let Some(revision) = inner.record_revisions.get_mut(id) {
            *revision = inner.revision.wrapping_add(1);
        }
        inner.summaries.insert(id.clone(), Arc::new(summary));
        remaining = remaining.saturating_sub(before);
    }
    inner.memory_bytes = remaining;
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::sync_channel;

    use super::*;
    use crate::record::{Body, ConnectionType, Direction, RecordState, RequestData, Timing};

    fn record(id: &str) -> Record {
        Record {
            id: id.to_owned(),
            started_at: "2026-12-16T12:00:00Z".to_owned(),
            http_version: "HTTP/1.1".to_owned(),
            client_addr: "127.0.0.1:50000".to_owned(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Http,
            client_request_url: "http://example.com/a".to_owned(),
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
                method: "GET".to_owned(),
                headers: Vec::new(),
                body: None,
            },
            response: None,
            error: None,
            websocket: None,
        }
    }

    fn record_with_body(id: &str, bytes: u64) -> Record {
        let mut record = record(id);
        record.request.body = Some(Body {
            data_base64: String::new(),
            captured_bytes: bytes,
            total_bytes: Some(bytes),
            truncated: false,
        });
        record
    }

    #[test]
    fn recording_controls_new_records() {
        let session = LiveSession::new(10, u64::MAX, false, None, RuntimeMessages::new());

        assert!(session.start_record(record("first")).is_none());
        session.set_recording(true);
        assert!(session.start_record(record("first")).is_some());
        assert_eq!(session.len(), 1);
    }

    #[test]
    fn forced_record_is_inserted_while_paused() {
        let session = LiveSession::new(10, u64::MAX, false, None, RuntimeMessages::new());

        let token = session.start_record_forced(record("replay")).unwrap();
        assert_eq!(session.len(), 1);
        assert!(session.record("replay").is_some());
        assert!(session.update_record(&token, |record| {
            record.state = RecordState::Completed;
        }));
        assert!(!session.recording());
    }

    #[test]
    fn clear_invalidates_inflight_tokens() {
        let session = LiveSession::new(10, u64::MAX, true, None, RuntimeMessages::new());
        let token = session.start_record(record("first")).unwrap();

        session.clear();

        assert!(!session.update_record(&token, |record| {
            record.state = RecordState::Completed;
        }));
        assert!(session.is_empty());
    }

    #[test]
    fn record_limit_evicts_oldest_records() {
        let session = LiveSession::new(2, u64::MAX, true, None, RuntimeMessages::new());
        session.start_record(record("first")).unwrap();
        session.start_record(record("second")).unwrap();
        session.start_record(record("third")).unwrap();

        let ids = session
            .summaries()
            .into_iter()
            .map(|summary| summary.id.clone())
            .collect::<Vec<_>>();

        assert_eq!(ids, ["second", "third"]);
    }

    #[test]
    fn tokens_commit_snapshots_to_the_writer() {
        let (sender, receiver) = sync_channel(8);
        let session = LiveSession::new(10, u64::MAX, true, Some(sender), RuntimeMessages::new());
        let token = session.start_record(record("first")).unwrap();
        assert!(matches!(
            receiver.try_recv(),
            Ok(AutosaveCommand::Append(_))
        ));

        assert!(session.commit_record(&token, |record| {
            record.state = RecordState::Completed;
        }));

        assert!(matches!(
            receiver.try_recv(),
            Ok(AutosaveCommand::Append(_))
        ));
    }

    #[test]
    fn console_clear_keeps_the_autosave_file_and_invalidates_tokens() {
        let (sender, receiver) = sync_channel(8);
        let session = LiveSession::new(10, u64::MAX, true, Some(sender), RuntimeMessages::new());
        let token = session.start_record(record("first")).unwrap();
        assert!(receiver.try_recv().is_ok());

        session.clear_console();

        assert!(session.is_empty());
        assert!(!session.commit_record(&token, |record| {
            record.state = RecordState::Completed;
        }));
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn memory_budget_drops_the_oldest_body() {
        let session = LiveSession::new(10, 100, true, None, RuntimeMessages::new());

        session.start_record(record_with_body("first", 60)).unwrap();
        session
            .start_record(record_with_body("second", 60))
            .unwrap();

        let first = session.record("first").unwrap();
        let second = session.record("second").unwrap();
        assert!(first.request.body.is_none());
        assert!(second.request.body.is_some());
    }

    #[test]
    fn record_revisions_track_individual_record_changes() {
        let session = LiveSession::new(10, u64::MAX, true, None, RuntimeMessages::new());
        let first = session.start_record(record("first")).unwrap();
        let second = session.start_record(record("second")).unwrap();
        let first_revision = session.record_revision("first").unwrap();
        let second_revision = session.record_revision("second").unwrap();

        session.update_record(&first, |record| {
            record.state = RecordState::Completed;
        });

        assert_ne!(session.record_revision("first"), Some(first_revision));
        assert_eq!(session.record_revision("second"), Some(second_revision));
        assert_ne!(
            session.record_revision("first"),
            session.record_revision("second")
        );

        session.commit_record(&second, |record| {
            record.state = RecordState::Completed;
        });
        assert_ne!(session.record_revision("second"), Some(second_revision));

        session.clear();
        assert_eq!(session.record_revision("first"), None);
    }

    #[test]
    fn trimming_bodies_updates_affected_record_revisions() {
        let session = LiveSession::new(10, 100, true, None, RuntimeMessages::new());
        session.start_record(record_with_body("first", 60)).unwrap();
        let first_revision = session.record_revision("first").unwrap();
        session
            .start_record(record_with_body("second", 60))
            .unwrap();

        assert_ne!(session.record_revision("first"), Some(first_revision));
    }

    #[test]
    fn committed_updates_and_trimming_keep_record_revisions_distinct() {
        let session = LiveSession::new(10, 80, true, None, RuntimeMessages::new());
        let first = session.start_record(record_with_body("first", 40)).unwrap();
        let second = session
            .start_record(record_with_body("second", 40))
            .unwrap();

        session.commit_record(&second, |record| {
            record.request.body = Some(Body {
                data_base64: String::new(),
                captured_bytes: 60,
                total_bytes: Some(60),
                truncated: false,
            });
        });
        let trimmed_revision = session.record_revision("first").unwrap();
        assert!(session.record("first").unwrap().request.body.is_none());

        session.update_record(&first, |record| {
            record.state = RecordState::Completed;
        });

        assert_ne!(session.record_revision("first"), Some(trimmed_revision));
    }

    #[test]
    fn runtime_messages_revision_advances_on_push() {
        let messages = RuntimeMessages::new();
        let initial = messages.revision();
        messages.push("first");
        let after_first = messages.revision();
        messages.push("second");

        assert_ne!(after_first, initial);
        assert_ne!(messages.revision(), after_first);
        assert_eq!(messages.recent(1), ["second"]);
    }

    #[test]
    fn runtime_messages_skip_consecutive_duplicates() {
        let messages = RuntimeMessages::new();
        messages.push("Copied curl command");
        let revision = messages.revision();
        messages.push("Copied curl command");

        assert_eq!(messages.revision(), revision);
        assert_eq!(messages.recent(2), ["Copied curl command"]);
    }

    #[test]
    fn runtime_messages_since_returns_new_sequences() {
        let messages = RuntimeMessages::new();
        messages.push("first");
        messages.push("second");
        let since: Vec<(u64, String)> = messages.since(0);
        assert_eq!(
            since
                .iter()
                .map(|(_, message)| message.as_str())
                .collect::<Vec<_>>(),
            ["first", "second"]
        );
        let last_sequence = since.last().unwrap().0;
        messages.push("third");
        let since = messages.since(last_sequence);
        assert_eq!(since.len(), 1);
        assert_eq!(since[0].1, "third");
    }

    #[test]
    fn record_snapshots_share_storage_until_the_record_is_updated() {
        let session = LiveSession::new(10, u64::MAX, true, None, RuntimeMessages::new());
        let token = session.start_record(record("first")).unwrap();
        let first = session.record("first").unwrap();
        let second = session.record("first").unwrap();
        assert!(Arc::ptr_eq(&first, &second));

        session.update_record(&token, |record| {
            record.state = RecordState::Completed;
        });
        let updated = session.record("first").unwrap();

        assert_eq!(first.state, RecordState::Pending);
        assert_eq!(updated.state, RecordState::Completed);
        assert!(!Arc::ptr_eq(&first, &updated));
    }

    #[test]
    fn shared_summaries_with_revisions_match_record_revisions() {
        let session = LiveSession::new(10, u64::MAX, true, None, RuntimeMessages::new());
        let token = session.start_record(record("first")).unwrap();
        let first_revision = session.record_revision("first").unwrap();

        let summaries = session.shared_summaries_with_revisions();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].0.id, "first");
        assert_eq!(summaries[0].1, first_revision);

        session.update_record(&token, |record| {
            record.state = RecordState::Completed;
        });
        let summaries = session.shared_summaries_with_revisions();
        assert_ne!(summaries[0].1, first_revision);
    }
}
