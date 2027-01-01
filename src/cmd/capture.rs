use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{self, BufWriter, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use base64::Engine as _;
use serde::Serialize;

use crate::defs::AccessMode;
use crate::proxy::upstream::UpstreamProxy;
use crate::record::{Body, Header, Record, RecordState, WebSocketDirection, WebSocketMessageKind};
use crate::session::{LiveSession, RuntimeMessages};
use crate::storage::DataDir;
use crate::storage::fsutil;
use crate::tui::app::GuideInfo;
use crate::tui::body_view;
use crate::tui::filter::Filter;
use crate::tui::startup::{RunningProxy, StartOptions, create_runtime, start_proxy};

const POLL_INTERVAL: Duration = Duration::from_millis(25);
const BODY_ENCODING_UTF8: &str = "utf-8";
const BODY_ENCODING_BASE64: &str = "base64";

/// 发现数据目录后运行 `reqlog capture`，启动代理并把完成的请求记录以 JSONL 输出。
pub fn run_command(
    mode: AccessMode,
    upstream: Option<String>,
    decrypt: bool,
    output: Option<PathBuf>,
    filter: Option<String>,
) -> anyhow::Result<ExitCode> {
    let data_dir = DataDir::discover().context("unable to locate the reqlog data directory")?;
    let upstream = upstream.as_deref().map(UpstreamProxy::parse).transpose()?;
    let filter_expression = filter;
    let filter = filter_expression
        .as_deref()
        .map(Filter::parse)
        .unwrap_or_default();
    let mut writer = OutputWriter::open(output.as_deref())?;
    let runtime = create_runtime()?;
    let running = start_proxy(
        &runtime,
        &data_dir,
        StartOptions {
            mode,
            save_session: false,
            upstream,
            recording: true,
            decrypt,
            announce_session: false,
        },
    )?;
    let RunningProxy {
        listen_addr,
        socks_addr,
        guide,
        system_proxy_status,
        mut proxy_guard,
        activity: _,
        session,
        messages,
        mut autosave_handle,
        quit,
        ..
    } = running;

    print_startup(StartupInfo {
        mode,
        decrypt,
        listen_addr,
        socks_addr,
        guide: guide.as_ref(),
        system_proxy_status: system_proxy_status.as_deref(),
    });
    let mut last_sequence = 0;
    print_new_messages(&messages, &mut last_sequence);
    print_output_info(output.as_deref(), filter_expression.as_deref());

    let mut handled = HashSet::new();
    let mut last_revision = u64::MAX;
    let mut result: io::Result<()> = loop {
        if quit.load(Ordering::Acquire) {
            break Ok(());
        }
        print_new_messages(&messages, &mut last_sequence);
        let revision = session.revision();
        if revision != last_revision {
            last_revision = revision;
            if let Err(error) =
                flush_records(&session, &mut handled, false, &filter, &mut |record| {
                    writer.write_record(record)
                })
            {
                break Err(error);
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    };
    print_new_messages(&messages, &mut last_sequence);
    if result.is_ok()
        && let Err(error) = flush_records(&session, &mut handled, true, &filter, &mut |record| {
            writer.write_record(record)
        })
    {
        result = Err(error);
    }

    let mut cleanup_errors = Vec::new();
    if let Some(mut guard) = proxy_guard.take()
        && let Err(error) = guard.restore()
    {
        cleanup_errors.push(error.to_string());
    }
    drop(runtime);
    drop(session);
    if let Some(handle) = autosave_handle.take() {
        handle.shutdown();
    }

    result.map_err(|error| anyhow::Error::new(error).context("failed to write captured record"))?;
    if cleanup_errors.is_empty() {
        Ok(ExitCode::SUCCESS)
    } else {
        anyhow::bail!("{}", cleanup_errors.join("\n"))
    }
}

struct StartupInfo<'a> {
    mode: AccessMode,
    decrypt: bool,
    listen_addr: SocketAddr,
    socks_addr: Option<SocketAddr>,
    guide: Option<&'a GuideInfo>,
    system_proxy_status: Option<&'a str>,
}

fn print_startup(info: StartupInfo<'_>) {
    let StartupInfo {
        mode,
        decrypt,
        listen_addr,
        socks_addr,
        guide,
        system_proxy_status,
    } = info;
    eprintln!("reqlog capture running (mode: {mode})");
    if !decrypt {
        eprintln!("HTTPS decryption: off (no CA; CONNECT traffic is tunneled)");
    }
    match guide {
        Some(guide) => {
            eprintln!("{}", guide.proxy_usage);
            eprintln!("HTTP proxy: {}", guide.proxy_url);
            if let Some(socks) = &guide.socks_label {
                eprintln!("SOCKS5 proxy: {socks}");
            }
            if let Some(url) = &guide.ca_url {
                eprintln!("CA download: {url}");
            }
            if !guide.ca_fingerprint_sha256.is_empty() {
                eprintln!("CA SHA-256: {}", guide.ca_fingerprint_sha256);
            }
            if let Some(command) = &guide.proxy_env_command {
                for line in command.lines() {
                    eprintln!("{line}");
                }
            }
            if !guide.addresses.is_empty() {
                let addresses = guide
                    .addresses
                    .iter()
                    .map(|address| format!("{} ({})", address.ip, address.interface))
                    .collect::<Vec<_>>()
                    .join(", ");
                eprintln!("Local addresses: {addresses}");
            }
            if let Some(error) = &guide.ca_error {
                eprintln!("CA download service error: {error}");
            }
            for warning in &guide.warnings {
                eprintln!("Warning: {warning}");
            }
        }
        None => {
            eprintln!("HTTP proxy: {listen_addr}");
            if let Some(socks) = socks_addr {
                eprintln!("SOCKS5 proxy: {socks}");
            }
            if let Some(status) = system_proxy_status {
                eprintln!("System proxy: {status}");
            }
        }
    }
}

fn print_output_info(output_path: Option<&Path>, filter: Option<&str>) {
    if let Some(path) = output_path {
        eprintln!("Writing JSONL records to {}", path.display());
    } else {
        eprintln!("Writing JSONL records to stdout");
    }
    if let Some(expression) = filter {
        eprintln!("Filter: {expression}");
    }
    eprintln!("Press Ctrl-C to stop.");
}

fn print_new_messages(messages: &RuntimeMessages, last_sequence: &mut u64) {
    for (sequence, message) in messages.since(*last_sequence) {
        eprintln!("{message}");
        *last_sequence = sequence;
    }
}

/// 输出一条完成的请求记录；`force` 为真时也输出尚未结束的 WebSocket 记录。
fn flush_records<F>(
    session: &LiveSession,
    handled: &mut HashSet<String>,
    force: bool,
    filter: &Filter,
    write: &mut F,
) -> io::Result<()>
where
    F: FnMut(&Record) -> io::Result<()>,
{
    for (summary, _) in session.shared_summaries_with_revisions() {
        if summary.state == RecordState::Pending || handled.contains(&summary.id) {
            continue;
        }
        let Some(record) = session.record(&summary.id) else {
            continue;
        };
        if !force && record.timing.completed_ms.is_none() {
            continue;
        }
        if filter.matches(&summary) && filter.matches_record(&record) {
            write(&record)?;
        }
        handled.insert(summary.id.clone());
    }
    Ok(())
}

struct OutputWriter {
    writer: Box<dyn Write>,
}

impl OutputWriter {
    fn open(path: Option<&Path>) -> anyhow::Result<Self> {
        let writer: Box<dyn Write> = match path {
            Some(path) => {
                let file = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(path)
                    .with_context(|| format!("failed to open output file {}", path.display()))?;
                fsutil::restrict_private_file(path).with_context(|| {
                    format!("failed to restrict permissions on {}", path.display())
                })?;
                Box::new(BufWriter::new(file))
            }
            None => Box::new(BufWriter::new(io::stdout())),
        };
        Ok(Self { writer })
    }

    fn write_record(&mut self, record: &Record) -> io::Result<()> {
        let capture = CaptureRecord::from_record(record);
        let line = serde_json::to_string(&capture).map_err(io::Error::other)?;
        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()
    }
}

#[derive(Debug, Serialize)]
struct CaptureRecord {
    id: String,
    started_at: String,
    method: String,
    url: String,
    http_version: String,
    client_addr: String,
    status: Option<u16>,
    duration_ms: Option<u64>,
    request: CaptureRequest,
    response: Option<CaptureResponse>,
    error: Option<String>,
    websocket: Option<CaptureWebSocket>,
}

impl CaptureRecord {
    fn from_record(record: &Record) -> Self {
        let (body, body_encoding, body_size, body_truncated) =
            body_fields(record.request.body.as_ref(), &record.request.headers);
        let request = CaptureRequest {
            headers: record.request.headers.clone(),
            body,
            body_encoding,
            body_size,
            body_truncated,
        };
        let response = record.response.as_ref().map(|response| {
            let (body, body_encoding, body_size, body_truncated) =
                body_fields(response.body.as_ref(), &response.headers);
            CaptureResponse {
                headers: response.headers.clone(),
                body,
                body_encoding,
                body_size,
                body_truncated,
            }
        });
        let websocket = record.websocket.as_ref().map(|websocket| CaptureWebSocket {
            truncated: websocket.truncated,
            messages: websocket
                .messages
                .iter()
                .map(|message| {
                    let (body, body_encoding, body_size, body_truncated) =
                        body_fields(Some(&message.payload), &[]);
                    CaptureWebSocketMessage {
                        elapsed_ms: message.elapsed_ms,
                        direction: message.direction,
                        kind: message.kind,
                        body,
                        body_encoding,
                        body_size,
                        body_truncated,
                        close_code: message.close_code,
                    }
                })
                .collect(),
        });
        Self {
            id: record.id.clone(),
            started_at: record.started_at.clone(),
            method: record.request.method.clone(),
            url: record.client_request_url.clone(),
            http_version: record.http_version.clone(),
            client_addr: record.client_addr.clone(),
            status: record
                .response
                .as_ref()
                .map(|response| response.status_code),
            duration_ms: record.timing.completed_ms,
            request,
            response,
            error: record.error.as_ref().map(|error| error.message.clone()),
            websocket,
        }
    }
}

#[derive(Debug, Serialize)]
struct CaptureRequest {
    headers: Vec<Header>,
    body: Option<String>,
    body_encoding: Option<&'static str>,
    body_size: Option<u64>,
    body_truncated: bool,
}

#[derive(Debug, Serialize)]
struct CaptureResponse {
    headers: Vec<Header>,
    body: Option<String>,
    body_encoding: Option<&'static str>,
    body_size: Option<u64>,
    body_truncated: bool,
}

#[derive(Debug, Serialize)]
struct CaptureWebSocket {
    truncated: bool,
    messages: Vec<CaptureWebSocketMessage>,
}

#[derive(Debug, Serialize)]
struct CaptureWebSocketMessage {
    elapsed_ms: u64,
    direction: WebSocketDirection,
    kind: WebSocketMessageKind,
    body: Option<String>,
    body_encoding: Option<&'static str>,
    body_size: Option<u64>,
    body_truncated: bool,
    close_code: Option<u16>,
}

fn body_fields(
    body: Option<&Body>,
    headers: &[Header],
) -> (Option<String>, Option<&'static str>, Option<u64>, bool) {
    let Some(body) = body else {
        return (None, None, None, false);
    };
    if body.captured_bytes == 0 {
        return (None, None, None, false);
    }
    let bytes = match body_view::decode_payload(body, headers) {
        Ok(payload) => payload.bytes,
        Err(_) => {
            return (
                Some(body.data_base64.clone()),
                Some(BODY_ENCODING_BASE64),
                Some(body.captured_bytes),
                body.truncated,
            );
        }
    };
    let size = bytes.len() as u64;
    if !bytes.contains(&0)
        && let Ok(text) = std::str::from_utf8(&bytes)
    {
        return (
            Some(text.to_owned()),
            Some(BODY_ENCODING_UTF8),
            Some(size),
            body.truncated,
        );
    }
    (
        Some(base64::engine::general_purpose::STANDARD.encode(&bytes)),
        Some(BODY_ENCODING_BASE64),
        Some(size),
        body.truncated,
    )
}

#[cfg(test)]
mod tests {
    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;
    use crate::record::{
        ConnectionType, Direction, RequestData, ResponseData, Timing, WebSocketData,
        WebSocketMessage,
    };

    fn header(name: &str, value: &str) -> Header {
        Header {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    fn body(bytes: &[u8]) -> Body {
        Body {
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            captured_bytes: bytes.len() as u64,
            total_bytes: Some(bytes.len() as u64),
            truncated: false,
        }
    }

    fn record(id: &str) -> Record {
        Record {
            id: id.to_owned(),
            started_at: "2026-12-25T12:00:00Z".to_owned(),
            http_version: "HTTP/1.1".to_owned(),
            client_addr: "127.0.0.1:50000".to_owned(),
            direction: Direction::Forward,
            connection_type: ConnectionType::Http,
            client_request_url: "https://example.com/path".to_owned(),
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
                method: "POST".to_owned(),
                headers: vec![header("Content-Type", "text/plain")],
                body: None,
            },
            response: None,
            error: None,
            websocket: None,
        }
    }

    #[test]
    fn flattens_record_fields_and_decodes_text_and_gzip_bodies() {
        let mut record = record("rec-1");
        record.request.body = Some(body(b"hello"));
        record.response = Some(ResponseData {
            status_code: 200,
            headers: vec![
                header("Content-Type", "text/plain"),
                header("Content-Encoding", "gzip"),
            ],
            body: Some(body(&gzip(b"world"))),
        });
        record.timing.completed_ms = Some(152);
        record.state = RecordState::Completed;

        let value = serde_json::to_value(CaptureRecord::from_record(&record)).unwrap();
        assert_eq!(value["id"], "rec-1");
        assert_eq!(value["method"], "POST");
        assert_eq!(value["url"], "https://example.com/path");
        assert_eq!(value["status"], 200);
        assert_eq!(value["duration_ms"], 152);
        assert_eq!(value["request"]["body"], "hello");
        assert_eq!(value["request"]["body_encoding"], "utf-8");
        assert_eq!(value["request"]["body_size"], 5);
        assert_eq!(value["request"]["body_truncated"], false);
        assert_eq!(
            value["request"]["headers"][0],
            serde_json::json!({"name": "Content-Type", "value": "text/plain"})
        );
        assert_eq!(value["response"]["body"], "world");
        assert_eq!(value["response"]["body_encoding"], "utf-8");
        assert_eq!(value["response"]["body_size"], 5);
        assert_eq!(value["error"], serde_json::Value::Null);
        assert_eq!(value["websocket"], serde_json::Value::Null);
    }

    #[test]
    fn binary_bodies_are_base64_encoded_and_metadata_is_kept() {
        let mut record = record("rec-2");
        record.request.body = Some(Body {
            data_base64: base64::engine::general_purpose::STANDARD.encode([0u8, 1, 2, 255]),
            captured_bytes: 4,
            total_bytes: Some(10),
            truncated: true,
        });
        record.response = Some(ResponseData {
            status_code: 500,
            headers: Vec::new(),
            body: None,
        });
        record.state = RecordState::Error;
        record.error = Some(crate::record::RecordError {
            message: "Upstream request failed".to_owned(),
            phase: None,
        });

        let value = serde_json::to_value(CaptureRecord::from_record(&record)).unwrap();
        assert_eq!(value["request"]["body_encoding"], "base64");
        assert_eq!(value["request"]["body"], "AAEC/w==");
        assert_eq!(value["request"]["body_size"], 4);
        assert_eq!(value["request"]["body_truncated"], true);
        assert_eq!(value["status"], 500);
        assert_eq!(value["response"]["body"], serde_json::Value::Null);
        assert_eq!(value["response"]["body_encoding"], serde_json::Value::Null);
        assert_eq!(value["error"], "Upstream request failed");
    }

    #[test]
    fn empty_bodies_are_serialized_as_null() {
        let mut record = record("rec-empty");
        record.request.body = Some(body(b""));

        let value = serde_json::to_value(CaptureRecord::from_record(&record)).unwrap();
        assert_eq!(value["request"]["body"], serde_json::Value::Null);
        assert_eq!(value["request"]["body_encoding"], serde_json::Value::Null);
        assert_eq!(value["request"]["body_size"], serde_json::Value::Null);
        assert_eq!(value["request"]["body_truncated"], false);
    }

    #[test]
    fn websocket_messages_include_decoded_payloads() {
        let mut record = record("rec-ws");
        record.connection_type = ConnectionType::WebSocket;
        record.state = RecordState::Completed;
        record.websocket = Some(WebSocketData {
            truncated: false,
            messages: vec![WebSocketMessage {
                elapsed_ms: 12,
                direction: WebSocketDirection::ClientToServer,
                kind: WebSocketMessageKind::Text,
                payload: body(b"ping"),
                close_code: None,
            }],
        });

        let value = serde_json::to_value(CaptureRecord::from_record(&record)).unwrap();
        let message = &value["websocket"]["messages"][0];
        assert_eq!(message["direction"], "client_to_server");
        assert_eq!(message["kind"], "text");
        assert_eq!(message["body"], "ping");
        assert_eq!(message["body_encoding"], "utf-8");
        assert_eq!(message["body_size"], 4);
    }

    #[test]
    fn flush_records_emits_each_record_once_and_waits_for_websocket_end() {
        let session = LiveSession::new(10, u64::MAX, true, None, RuntimeMessages::new());
        let mut emitted = HashSet::new();
        let mut written = Vec::new();

        let pending = session.start_record(record("http")).unwrap();
        flush_records(
            &session,
            &mut emitted,
            false,
            &Filter::default(),
            &mut |record| {
                written.push(record.id.clone());
                Ok(())
            },
        )
        .unwrap();
        assert!(written.is_empty());

        session.commit_record(&pending, |record| {
            record.state = RecordState::Completed;
            record.timing.completed_ms = Some(10);
        });
        flush_records(
            &session,
            &mut emitted,
            false,
            &Filter::default(),
            &mut |record| {
                written.push(record.id.clone());
                Ok(())
            },
        )
        .unwrap();
        flush_records(
            &session,
            &mut emitted,
            false,
            &Filter::default(),
            &mut |record| {
                written.push(record.id.clone());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(written, ["http"]);

        let mut websocket = record("ws");
        websocket.connection_type = ConnectionType::WebSocket;
        websocket.websocket = Some(WebSocketData::default());
        let ws = session.start_record(websocket).unwrap();
        session.commit_record(&ws, |record| {
            record.state = RecordState::Completed;
        });
        flush_records(
            &session,
            &mut emitted,
            false,
            &Filter::default(),
            &mut |record| {
                written.push(record.id.clone());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(written, ["http"]);

        session.commit_record(&ws, |record| {
            record.timing.completed_ms = Some(25);
        });
        flush_records(
            &session,
            &mut emitted,
            false,
            &Filter::default(),
            &mut |record| {
                written.push(record.id.clone());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(written, ["http", "ws"]);
    }

    #[test]
    fn force_flush_emits_open_websocket_records_but_not_pending_http() {
        let session = LiveSession::new(10, u64::MAX, true, None, RuntimeMessages::new());
        let mut emitted = HashSet::new();
        let mut written = Vec::new();
        session.start_record(record("pending"));
        let mut websocket = record("ws");
        websocket.connection_type = ConnectionType::WebSocket;
        websocket.websocket = Some(WebSocketData::default());
        let ws = session.start_record(websocket).unwrap();
        session.commit_record(&ws, |record| {
            record.state = RecordState::Completed;
        });

        flush_records(
            &session,
            &mut emitted,
            true,
            &Filter::default(),
            &mut |record| {
                written.push(record.id.clone());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(written, ["ws"]);
    }

    #[test]
    fn filter_limits_output_and_skips_filtered_records() {
        let session = LiveSession::new(10, u64::MAX, true, None, RuntimeMessages::new());
        let mut handled = HashSet::new();
        let mut written = Vec::new();
        let matching = session.start_record(record("match")).unwrap();
        let mut other = record("other");
        other.client_request_url = "https://other.example.org/x".to_owned();
        other.request.method = "GET".to_owned();
        let non_matching = session.start_record(other).unwrap();
        for token in [&matching, &non_matching] {
            session.commit_record(token, |record| {
                record.state = RecordState::Completed;
                record.timing.completed_ms = Some(5);
            });
        }
        let filter = Filter::parse("host:example.com method:POST");
        flush_records(&session, &mut handled, false, &filter, &mut |record| {
            written.push(record.id.clone());
            Ok(())
        })
        .unwrap();
        flush_records(&session, &mut handled, false, &filter, &mut |record| {
            written.push(record.id.clone());
            Ok(())
        })
        .unwrap();
        assert_eq!(written, ["match"]);
    }

    #[test]
    fn filter_matches_header_and_body_conditions() {
        let session = LiveSession::new(10, u64::MAX, true, None, RuntimeMessages::new());
        let mut handled = HashSet::new();
        let mut written = Vec::new();
        let mut matching = record("body-match");
        matching.request.body = Some(body(b"secret-token"));
        let mut non_matching = record("body-other");
        non_matching.request.body = Some(body(b"plain"));
        for record in [matching, non_matching] {
            let token = session.start_record(record).unwrap();
            session.commit_record(&token, |record| {
                record.state = RecordState::Completed;
                record.timing.completed_ms = Some(5);
            });
        }
        let filter = Filter::parse("body:secret-token");
        flush_records(&session, &mut handled, false, &filter, &mut |record| {
            written.push(record.id.clone());
            Ok(())
        })
        .unwrap();
        assert_eq!(written, ["body-match"]);
    }

    #[test]
    fn output_writer_writes_one_json_line_per_record() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("capture.jsonl");
        let mut record = record("rec-3");
        record.request.body = Some(body(b"payload"));
        record.state = RecordState::Completed;
        record.timing.completed_ms = Some(7);

        let mut writer = OutputWriter::open(Some(&path)).unwrap();
        writer.write_record(&record).unwrap();
        writer.write_record(&record).unwrap();
        drop(writer);

        let content = std::fs::read_to_string(&path).unwrap();
        let lines = content.lines().collect::<Vec<_>>();
        assert_eq!(lines.len(), 2);
        let value: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(value["request"]["body"], "payload");
        assert_eq!(value["id"], "rec-3");
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }
}
