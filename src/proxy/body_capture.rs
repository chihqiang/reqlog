use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Instant;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use http_body_util::BodyExt as _;
use http_body_util::combinators::{BoxBody, UnsyncBoxBody};
use hyper::body::{Body as HttpBody, Frame};
use tokio::sync::mpsc;

use crate::config::limits::{
    BODY_PUBLISH_BYTES, BODY_PUBLISH_INTERVAL, BODY_PUBLISH_INTERVAL_SCALE_BYTES,
};
use crate::record::{Body, Phase, Record, RecordError, RecordState};
use crate::session::{LiveSession, RecordToken};

const CHANNEL_FRAMES: usize = 8;

/// 返回当前捕获长度下触发实时发布的最小新增字节数，正文越大发布粒度越大。
fn publish_threshold(captured_len: usize) -> usize {
    BODY_PUBLISH_BYTES.max(captured_len / 4)
}

/// 返回当前捕获长度下的时间触发间隔，避免大正文在慢速流中高频重复序列化。
fn publish_interval(captured_len: usize) -> std::time::Duration {
    let scale = u32::try_from(captured_len / BODY_PUBLISH_INTERVAL_SCALE_BYTES)
        .unwrap_or(u32::MAX)
        .max(1);
    BODY_PUBLISH_INTERVAL.saturating_mul(scale)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BodyPart {
    Request,
    Response,
}

pub(super) struct BodyState {
    session: Arc<LiveSession>,
    token: RecordToken,
    part: BodyPart,
    limit: u64,
    started: Instant,
    captured: Vec<u8>,
    total: u64,
    last_published_len: usize,
    last_publish: Instant,
    finished: bool,
}

impl BodyState {
    /// 为目标记录初始化请求或响应正文的捕获状态，保存上限与开始时间。
    pub(super) fn new(
        session: Arc<LiveSession>,
        token: RecordToken,
        part: BodyPart,
        limit: u64,
        started: Instant,
    ) -> Self {
        Self {
            session,
            token,
            part,
            limit,
            started,
            captured: Vec::new(),
            total: 0,
            last_published_len: 0,
            last_publish: Instant::now(),
            finished: false,
        }
    }

    /// 累加正文总字节数，仅保留不超过上限的内容，并在达到批量阈值时增量发布到记录。
    fn push(&mut self, data: &[u8]) {
        self.total = self
            .total
            .saturating_add(u64::try_from(data.len()).unwrap_or(u64::MAX));
        if self.captured.len() as u64 >= self.limit {
            return;
        }
        let remaining = self.limit - self.captured.len() as u64;
        let take = usize::try_from(remaining.min(data.len() as u64)).unwrap_or(data.len());
        self.captured.extend_from_slice(&data[..take]);
        if self.last_published_len == 0
            || self.captured.len().saturating_sub(self.last_published_len)
                >= publish_threshold(self.captured.len())
            || self.last_publish.elapsed() >= publish_interval(self.captured.len())
        {
            self.publish_live();
        }
    }

    /// 将当前已捕获的正文写入实时记录，并更新本次发布的位置与时间。
    fn publish_live(&mut self) {
        let body = self.make_body(None);
        let part = self.part;
        let session = Arc::clone(&self.session);
        session.update_record(&self.token, |record| {
            apply_body(record, part, body);
        });
        self.last_published_len = self.captured.len();
        self.last_publish = Instant::now();
    }

    /// 结束正文捕获，按请求或响应阶段写入耗时；响应阶段会提交完成记录并清除错误。
    fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let body = self.make_body(Some(self.total));
        let elapsed = elapsed_ms(self.started);
        match self.part {
            BodyPart::Request => {
                self.session.update_record(&self.token, |record| {
                    apply_body(record, self.part, body);
                    record.timing.request_sent_ms = Some(elapsed);
                });
            }
            BodyPart::Response => {
                self.session.commit_record(&self.token, |record| {
                    apply_body(record, self.part, body);
                    record.timing.response_headers_ms.get_or_insert(elapsed);
                    record.timing.completed_ms = Some(elapsed);
                    record.state = RecordState::Completed;
                    record.error = None;
                });
            }
        }
    }

    /// 将正文捕获标记为失败，按请求或响应阶段提交错误记录与失败原因。
    fn fail(&mut self, message: String) {
        if self.finished {
            return;
        }
        self.finished = true;
        let body = self.make_body(Some(self.total));
        let elapsed = elapsed_ms(self.started);
        let phase = match self.part {
            BodyPart::Request => Phase::RequestSent,
            BodyPart::Response => Phase::ResponseComplete,
        };
        self.session.commit_record(&self.token, |record| {
            apply_body(record, self.part, body);
            record.timing.completed_ms = Some(elapsed);
            record.state = RecordState::Error;
            record.error = Some(RecordError {
                message,
                phase: Some(phase),
            });
        });
    }

    /// 用已捕获内容构造记录正文，包含 base64 数据、捕获量、总量与截断标记。
    fn make_body(&self, total_bytes: Option<u64>) -> Body {
        Body {
            data_base64: STANDARD.encode(&self.captured),
            captured_bytes: self.captured.len() as u64,
            total_bytes,
            truncated: self.total > self.captured.len() as u64,
        }
    }
}

fn apply_body(record: &mut Record, part: BodyPart, body: Body) {
    match part {
        BodyPart::Request => record.request.body = Some(body),
        BodyPart::Response => {
            if let Some(response) = &mut record.response {
                response.body = Some(body);
            }
        }
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

struct ChannelBody<E> {
    receiver: Mutex<mpsc::Receiver<Result<Frame<Bytes>, E>>>,
}

impl<E> ChannelBody<E> {
    fn new(receiver: mpsc::Receiver<Result<Frame<Bytes>, E>>) -> Self {
        Self {
            receiver: Mutex::new(receiver),
        }
    }
}

impl<E> HttpBody for ChannelBody<E>
where
    E: Send + 'static,
{
    type Data = Bytes;
    type Error = E;

    fn poll_frame(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let mut receiver = this
            .receiver
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        receiver.poll_recv(context)
    }
}

pub(super) fn capture_body<B>(body: B, state: BodyState) -> BoxBody<Bytes, B::Error>
where
    B: HttpBody<Data = Bytes> + Unpin + Send + 'static,
    B::Error: std::fmt::Display + Send + 'static,
{
    let receiver = spawn_capture_task(body, state);
    BoxBody::new(ChannelBody::new(receiver))
}

pub(super) fn capture_body_unsync<B>(body: B, state: BodyState) -> UnsyncBoxBody<Bytes, B::Error>
where
    B: HttpBody<Data = Bytes> + Unpin + Send + 'static,
    B::Error: std::fmt::Display + Send + 'static,
{
    let receiver = spawn_capture_task(body, state);
    UnsyncBoxBody::new(ChannelBody::new(receiver))
}

/// 启动后台任务消费原始正文流，逐帧转发给消费方并增量捕获，结束时写入完成或错误状态。
fn spawn_capture_task<B>(
    body: B,
    mut state: BodyState,
) -> mpsc::Receiver<Result<Frame<Bytes>, B::Error>>
where
    B: HttpBody<Data = Bytes> + Unpin + Send + 'static,
    B::Error: std::fmt::Display + Send + 'static,
{
    let (sender, receiver) = mpsc::channel(CHANNEL_FRAMES);
    tokio::spawn(async move {
        let mut body = body;
        loop {
            match body.frame().await {
                Some(Ok(frame)) => {
                    if let Some(data) = frame.data_ref() {
                        state.push(data);
                    }
                    if sender.send(Ok(frame)).await.is_err() {
                        state.fail("body consumer disconnected".to_owned());
                        break;
                    }
                }
                Some(Err(error)) => {
                    state.fail(format!("body stream error: {error}"));
                    let _ = sender.send(Err(error)).await;
                    break;
                }
                None => {
                    state.finish();
                    break;
                }
            }
        }
    });
    receiver
}

pub(super) fn capture_hudsucker_body(body: hudsucker::Body, state: BodyState) -> hudsucker::Body {
    hudsucker::Body::from(capture_body(body, state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_threshold_and_interval_scale_with_captured_size() {
        assert_eq!(publish_threshold(1024), BODY_PUBLISH_BYTES);
        assert_eq!(publish_threshold(8 * 1024 * 1024), 2 * 1024 * 1024);
        assert_eq!(publish_interval(1024), BODY_PUBLISH_INTERVAL);
        assert_eq!(publish_interval(2 * 1024 * 1024), BODY_PUBLISH_INTERVAL * 4);
    }
}
