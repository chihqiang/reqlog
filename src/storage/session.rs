use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead as _, BufReader, BufWriter, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use thiserror::Error;
use uuid::Uuid;

use crate::config::AccessMode;
use crate::record::{Record, RecordSummary};
use crate::storage::DataDir;
use crate::storage::fsutil;

/// 写入会话文件第一行的版本号。
pub const SESSION_FORMAT_VERSION: u32 = 1;

/// 会话文件中的一行 JSONL。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionLine {
    /// 模式与格式版本元数据。
    Session {
        /// 会话格式版本。
        version: u32,
        /// 拥有该会话的模式。
        mode: AccessMode,
    },
    /// 一条捕获的记录。
    Record {
        /// 捕获的记录。
        record: Box<Record>,
    },
}

/// 读取会话文件的结果。
#[derive(Debug)]
pub struct SessionRead<T> {
    /// 会话文件是否存在。
    pub file_exists: bool,
    /// 由记录产生的值。
    pub value: T,
    /// 非致命问题，例如末尾不完整的记录。
    pub warnings: Vec<String>,
}

/// 读取会话文件时发现的错误。
#[derive(Debug, Error)]
pub enum SessionError {
    /// 无法打开会话文件。
    #[error("Failed to open session file {path}: {source}")]
    Open {
        /// 会话文件路径。
        path: PathBuf,
        /// 底层文件系统错误。
        #[source]
        source: io::Error,
    },
    /// 无法读取会话文件。
    #[error("Failed to read session file {path}: {source}")]
    Read {
        /// 会话文件路径。
        path: PathBuf,
        /// 底层文件系统错误。
        #[source]
        source: io::Error,
    },
    /// 会话文件没有元数据行。
    #[error("Session file {path} is missing its header")]
    MissingHeader {
        /// 会话文件路径。
        path: PathBuf,
    },
    /// 会话头部格式错误。
    #[error("Invalid session header in {path}: {message}")]
    Header {
        /// 会话文件路径。
        path: PathBuf,
        /// 解析或语义错误。
        message: String,
    },
    /// 不支持该会话格式版本。
    #[error("Unsupported session format version {version} in {path}")]
    UnsupportedVersion {
        /// 会话文件路径。
        path: PathBuf,
        /// 头部中找到的版本。
        version: u32,
    },
    /// 该会话属于另一个访问模式。
    #[error("Session file {path} declares mode {actual}, expected {expected}")]
    ModeMismatch {
        /// 会话文件路径。
        path: PathBuf,
        /// 请求的访问模式。
        expected: AccessMode,
        /// 会话头部声明的模式。
        actual: AccessMode,
    },
    /// 以换行结尾的记录行格式错误。
    #[error("Invalid session record at {path}:{line}: {message}")]
    Line {
        /// 会话文件路径。
        path: PathBuf,
        /// 从 1 开始的行号。
        line: usize,
        /// 解析或语义错误。
        message: String,
    },
    /// 无法读取当前会话指针。
    #[error("Failed to read current-session pointer {path}: {source}")]
    PointerRead {
        /// 指针文件路径。
        path: PathBuf,
        /// 底层文件系统错误。
        #[source]
        source: io::Error,
    },
    /// 当前会话指针格式错误。
    #[error("Invalid current-session pointer at {path}: {message}")]
    Pointer {
        /// 指针文件路径。
        path: PathBuf,
        /// 解析或语义错误。
        message: String,
    },
    /// 指针所选的会话文件缺失。
    #[error("Current session file {path} for {mode} mode is missing")]
    MissingCurrent {
        /// 缺失的会话文件。
        path: PathBuf,
        /// 当前会话缺失的模式。
        mode: AccessMode,
    },
    /// 会话选择器匹配到多个已保存会话。
    #[error("Ambiguous session selector '{target}'; matches: {matches}")]
    AmbiguousSession {
        /// 用户传入的选择器。
        target: String,
        /// 匹配到的会话 ID，以逗号分隔。
        matches: String,
    },
    /// 无法列出保存会话目录。
    #[error("Failed to list saved sessions in {path}: {source}")]
    ListSessions {
        /// 会话目录路径。
        path: PathBuf,
        /// 底层文件系统错误。
        #[source]
        source: io::Error,
    },
    /// 保存会话目录中没有任何可加载的会话文件。
    #[error("No saved sessions found in {path}")]
    NoSavedSessions {
        /// 会话目录路径。
        path: PathBuf,
    },
}

/// 序列化或写入会话文件时发现的错误。
#[derive(Debug, Error)]
pub enum SessionWriteError {
    /// 无法序列化会话行。
    #[error("Failed to serialize session data: {0}")]
    Serialize(#[from] serde_json::Error),
    /// 无法写入会话文件。
    #[error("Failed to write session file {path}: {source}")]
    Write {
        /// 会话文件路径。
        path: PathBuf,
        /// 底层文件系统错误。
        #[source]
        source: io::Error,
    },
}

/// 返回 `mode` 的传统回退 JSONL 路径。
///
/// 新的 TUI 会话使用 [`session_file`] 和生成的会话 ID。当不存在当前会话
/// 指针时，此固定路径仍可读取。
pub fn current_session_file(data_dir: &DataDir, mode: AccessMode) -> PathBuf {
    data_dir
        .sessions_dir()
        .join(format!("{}.jsonl", mode.as_str()))
}

/// 生成新的会话标识符。
pub fn new_session_id() -> String {
    Uuid::new_v4().to_string()
}

/// 返回 `session_id` 的会话文件路径。
pub fn session_file(data_dir: &DataDir, session_id: &str) -> PathBuf {
    data_dir.sessions_dir().join(format!("{session_id}.jsonl"))
}

/// 解析 `--load-session` 目标。
///
/// 支持 `latest`、已有文件路径、`sessions/` 下的文件名、会话 ID，
/// 以及能唯一匹配一个会话的 ID 前缀。未匹配到会话 ID 时返回预期的会话路径，
/// 由读取阶段报告该路径不存在。
pub fn resolve_load_session(data_dir: &DataDir, target: &Path) -> Result<PathBuf, SessionError> {
    if target.is_file() {
        return Ok(target.to_path_buf());
    }
    let sessions_dir = data_dir.sessions_dir();
    if target == Path::new("latest") {
        return latest_saved_session(&sessions_dir);
    }
    if target.is_absolute() || target.components().count() != 1 {
        return Ok(target.to_path_buf());
    }
    let Some(name) = target.to_str() else {
        return Ok(target.to_path_buf());
    };
    let exact = sessions_dir.join(if name.ends_with(".jsonl") {
        name.to_owned()
    } else {
        format!("{name}.jsonl")
    });
    if exact.is_file() {
        return Ok(exact);
    }
    let prefix = name.strip_suffix(".jsonl").unwrap_or(name);
    let entries = match fs::read_dir(&sessions_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(exact),
        Err(source) => {
            return Err(SessionError::ListSessions {
                path: sessions_dir,
                source,
            });
        }
    };
    let mut matches = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| SessionError::ListSessions {
            path: sessions_dir.clone(),
            source,
        })?;
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        let Some(stem) = file_name.strip_suffix(".jsonl") else {
            continue;
        };
        if stem.starts_with(prefix) && entry.path().is_file() {
            matches.push(stem.to_owned());
        }
    }
    matches.sort();
    match matches.len() {
        0 => Ok(exact),
        1 => Ok(sessions_dir.join(format!("{}.jsonl", matches[0]))),
        _ => Err(SessionError::AmbiguousSession {
            target: name.to_owned(),
            matches: matches.join(", "),
        }),
    }
}

fn latest_saved_session(sessions_dir: &Path) -> Result<PathBuf, SessionError> {
    let entries = match fs::read_dir(sessions_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(SessionError::NoSavedSessions {
                path: sessions_dir.to_path_buf(),
            });
        }
        Err(source) => {
            return Err(SessionError::ListSessions {
                path: sessions_dir.to_path_buf(),
                source,
            });
        }
    };
    let mut latest: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries {
        let entry = entry.map_err(|source| SessionError::ListSessions {
            path: sessions_dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("jsonl")
            || !path.is_file()
        {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        let replace = match &latest {
            None => true,
            Some((current, current_path)) => {
                modified > *current || (modified == *current && path > *current_path)
            }
        };
        if replace {
            latest = Some((modified, path));
        }
    }
    latest
        .map(|(_, path)| path)
        .ok_or_else(|| SessionError::NoSavedSessions {
            path: sessions_dir.to_path_buf(),
        })
}

fn current_session_pointer_file(data_dir: &DataDir, mode: AccessMode) -> PathBuf {
    data_dir
        .state_dir()
        .join(format!("current-session-{}.txt", mode.as_str()))
}

/// 将 `session_id` 选为 `mode` 的当前会话。
pub fn set_current_session(
    data_dir: &DataDir,
    mode: AccessMode,
    session_id: &str,
) -> Result<(), SessionWriteError> {
    let pointer = current_session_pointer_file(data_dir, mode);
    if Uuid::parse_str(session_id).is_err() {
        return Err(write_error(
            &pointer,
            io::Error::new(io::ErrorKind::InvalidInput, "invalid session ID"),
        ));
    }
    fsutil::write_private_atomic(&pointer, session_id.as_bytes())
        .map_err(|source| write_error(&pointer, source))
}

/// 解析 `mode` 的最新会话文件。
///
/// 新会话以其会话 ID 命名，并通过 `state/` 下的指针进行选择。指针缺失
/// 时回退到传统的 `<mode>.jsonl` 文件，
/// 以便现有会话仍可读取。
pub fn latest_session_file(data_dir: &DataDir, mode: AccessMode) -> Result<PathBuf, SessionError> {
    let pointer = current_session_pointer_file(data_dir, mode);
    match fs::read_to_string(&pointer) {
        Ok(contents) => {
            let session_id = contents.trim();
            if Uuid::parse_str(session_id).is_err() {
                return Err(SessionError::Pointer {
                    path: pointer,
                    message: "expected a UUID session ID".to_owned(),
                });
            }
            let path = session_file(data_dir, session_id);
            if !path.is_file() {
                return Err(SessionError::MissingCurrent { path, mode });
            }
            Ok(path)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Ok(current_session_file(data_dir, mode))
        }
        Err(source) => Err(SessionError::PointerRead {
            path: pointer,
            source,
        }),
    }
}

/// 序列化会话文件的元数据行。
pub fn session_header_line(mode: AccessMode) -> Result<String, serde_json::Error> {
    serde_json::to_string(&SessionLine::Session {
        version: SESSION_FORMAT_VERSION,
        mode,
    })
}

/// 序列化一条记录快照行。
pub fn session_record_line(record: &Record) -> Result<String, serde_json::Error> {
    let record = serde_json::to_string(record)?;
    Ok(format!("{{\"type\":\"record\",\"record\":{record}}}"))
}

/// 原子地用 `records` 替换会话文件。
pub fn compact_session_file(
    path: &Path,
    mode: AccessMode,
    records: &[Record],
) -> Result<(), SessionWriteError> {
    let parent = path
        .parent()
        .ok_or_else(|| write_error(path, io::Error::other("session path has no parent")))?;
    let mut temporary =
        NamedTempFile::new_in(parent).map_err(|source| write_error(path, source))?;
    fsutil::restrict_private_file(temporary.path()).map_err(|source| write_error(path, source))?;

    {
        let mut writer = BufWriter::new(temporary.as_file_mut());
        let header = session_header_line(mode)?;
        writer
            .write_all(header.as_bytes())
            .map_err(|source| write_error(path, source))?;
        writer
            .write_all(b"\n")
            .map_err(|source| write_error(path, source))?;
        for record in records {
            let line = session_record_line(record)?;
            writer
                .write_all(line.as_bytes())
                .map_err(|source| write_error(path, source))?;
            writer
                .write_all(b"\n")
                .map_err(|source| write_error(path, source))?;
        }
        writer.flush().map_err(|source| write_error(path, source))?;
    }

    temporary
        .as_file()
        .sync_all()
        .map_err(|source| write_error(path, source))?;
    temporary
        .persist(path)
        .map_err(|error| write_error(path, error.error))?;
    Ok(())
}

/// 原子地替换 `mode` 的传统当前会话文件。
pub fn compact_session(
    data_dir: &DataDir,
    mode: AccessMode,
    records: &[Record],
) -> Result<(), SessionWriteError> {
    let path = current_session_file(data_dir, mode);
    compact_session_file(&path, mode, records)
}

fn write_error(path: &Path, source: io::Error) -> SessionWriteError {
    SessionWriteError::Write {
        path: path.to_path_buf(),
        source,
    }
}

/// 从 `mode` 的最新会话中读取精简的列表摘要。
///
/// 文件逐条记录处理，因此较早记录的主体
/// 不会保留在内存中。
pub fn read_summaries(
    data_dir: &DataDir,
    mode: AccessMode,
) -> Result<SessionRead<Vec<RecordSummary>>, SessionError> {
    let read = read_session(
        data_dir,
        mode,
        SnapshotAccumulator::new(),
        |records, record| {
            records.insert(record.id.clone(), record.summary());
        },
    )?;
    Ok(SessionRead {
        file_exists: read.file_exists,
        value: read.value.into_values(),
        warnings: read.warnings,
    })
}

/// 在 `mode` 的最新会话中按 ID 查找一条记录。
pub fn read_record(
    data_dir: &DataDir,
    mode: AccessMode,
    id: &str,
) -> Result<SessionRead<Option<Record>>, SessionError> {
    read_session(data_dir, mode, None, |found, record| {
        if record.id == id {
            *found = Some(record);
        }
    })
}

/// 读取 `mode` 的最新会话中每条记录的最新快照。
///
/// 同一 ID 的较晚快照会替换较早快照，同时保留
/// 该 ID 首次出现的顺序。
pub fn read_records(
    data_dir: &DataDir,
    mode: AccessMode,
) -> Result<SessionRead<Vec<Record>>, SessionError> {
    let read = read_session(
        data_dir,
        mode,
        SnapshotAccumulator::new(),
        |records, record| {
            records.insert(record.id.clone(), record);
        },
    )?;
    Ok(SessionRead {
        file_exists: read.file_exists,
        value: read.value.into_values(),
        warnings: read.warnings,
    })
}

/// 从 `mode` 的最新会话中读取并累积记录。
fn read_session<T, F>(
    data_dir: &DataDir,
    mode: AccessMode,
    initial: T,
    visit: F,
) -> Result<SessionRead<T>, SessionError>
where
    F: FnMut(&mut T, Record),
{
    let path = latest_session_file(data_dir, mode)?;
    let (_, read) = read_session_file_at(&path, Some(mode), initial, visit)?;
    Ok(read)
}

/// 从任意会话文件路径读取每条记录的最新快照，并返回会话头部声明的访问模式与告警。
pub fn read_session_file(
    path: &Path,
) -> Result<SessionRead<(AccessMode, Vec<Record>)>, SessionError> {
    let (mode, read) =
        read_session_file_at(path, None, SnapshotAccumulator::new(), |records, record| {
            records.insert(record.id.clone(), record);
        })?;
    Ok(SessionRead {
        file_exists: read.file_exists,
        value: (mode.unwrap_or(AccessMode::System), read.value.into_values()),
        warnings: read.warnings,
    })
}

/// 读取并校验会话文件头部，再逐行解析记录交给 `visit` 累积到 `initial` 中。
///
/// 文件不存在时返回空结果；完整但损坏的行返回错误，末尾不完整的行只记录警告。
fn read_session_file_at<T, F>(
    path_input: &Path,
    expected_mode: Option<AccessMode>,
    initial: T,
    mut visit: F,
) -> Result<(Option<AccessMode>, SessionRead<T>), SessionError>
where
    F: FnMut(&mut T, Record),
{
    let path = path_input.to_path_buf();
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok((
                None,
                SessionRead {
                    file_exists: false,
                    value: initial,
                    warnings: Vec::new(),
                },
            ));
        }
        Err(source) => {
            return Err(SessionError::Open { path, source });
        }
    };
    let mut reader = BufReader::new(file);

    let mut buffer = Vec::new();
    let read = reader
        .read_until(b'\n', &mut buffer)
        .map_err(|source| SessionError::Read {
            path: path.clone(),
            source,
        })?;
    if read == 0 {
        return Err(SessionError::MissingHeader { path });
    }
    let header_text = line_text(&buffer, &path)?;
    if header_text.trim().is_empty() {
        return Err(SessionError::Header {
            path,
            message: "header line is empty".to_owned(),
        });
    }
    let header = serde_json::from_str::<SessionLine>(header_text.trim()).map_err(|error| {
        SessionError::Header {
            path: path.clone(),
            message: error.to_string(),
        }
    })?;
    let SessionLine::Session {
        version,
        mode: actual,
    } = header
    else {
        return Err(SessionError::Header {
            path,
            message: "expected a session header line".to_owned(),
        });
    };
    if version != SESSION_FORMAT_VERSION {
        return Err(SessionError::UnsupportedVersion { path, version });
    }
    if let Some(expected) = expected_mode
        && actual != expected
    {
        return Err(SessionError::ModeMismatch {
            path,
            expected,
            actual,
        });
    }

    let mut warnings = Vec::new();
    let mut value = initial;
    let mut line_number = 2usize;
    loop {
        buffer.clear();
        let read = reader
            .read_until(b'\n', &mut buffer)
            .map_err(|source| SessionError::Read {
                path: path.clone(),
                source,
            })?;
        if read == 0 {
            break;
        }
        let has_newline = buffer.ends_with(b"\n");
        let raw_line = trim_line(&buffer);
        if raw_line.is_empty() {
            line_number += 1;
            continue;
        }
        let text = match std::str::from_utf8(raw_line) {
            Ok(text) => text,
            Err(error) => {
                if !has_newline {
                    warnings.push(incomplete_line_warning(
                        &path,
                        line_number,
                        &error.to_string(),
                    ));
                    break;
                }
                return Err(SessionError::Line {
                    path,
                    line: line_number,
                    message: format!("line is not valid UTF-8: {error}"),
                });
            }
        };
        let parsed = match serde_json::from_str::<SessionLine>(text.trim()) {
            Ok(parsed) => parsed,
            Err(error) => {
                if !has_newline {
                    warnings.push(incomplete_line_warning(
                        &path,
                        line_number,
                        &error.to_string(),
                    ));
                    break;
                }
                return Err(SessionError::Line {
                    path,
                    line: line_number,
                    message: error.to_string(),
                });
            }
        };
        let SessionLine::Record { record } = parsed else {
            return Err(SessionError::Line {
                path,
                line: line_number,
                message: "unexpected session header after the first line".to_owned(),
            });
        };
        let record = *record;
        if record.id.trim().is_empty() {
            return Err(SessionError::Line {
                path,
                line: line_number,
                message: "record ID must not be empty".to_owned(),
            });
        }
        visit(&mut value, record);
        line_number += 1;
    }
    Ok((
        Some(actual),
        SessionRead {
            file_exists: true,
            value,
            warnings,
        },
    ))
}

struct SnapshotAccumulator<T> {
    positions: HashMap<String, usize>,
    values: Vec<T>,
}

impl<T> SnapshotAccumulator<T> {
    fn new() -> Self {
        Self {
            positions: HashMap::new(),
            values: Vec::new(),
        }
    }

    fn insert(&mut self, id: String, value: T) {
        if let Some(position) = self.positions.get(&id).copied() {
            self.values[position] = value;
        } else {
            self.positions.insert(id.clone(), self.values.len());
            self.values.push(value);
        }
    }

    fn into_values(self) -> Vec<T> {
        self.values
    }
}

fn line_text<'a>(buffer: &'a [u8], path: &Path) -> Result<&'a str, SessionError> {
    std::str::from_utf8(trim_line(buffer)).map_err(|error| SessionError::Header {
        path: path.to_path_buf(),
        message: format!("header line is not valid UTF-8: {error}"),
    })
}

fn trim_line(buffer: &[u8]) -> &[u8] {
    let mut end = buffer.len();
    if end > 0 && buffer[end - 1] == b'\n' {
        end -= 1;
    }
    if end > 0 && buffer[end - 1] == b'\r' {
        end -= 1;
    }
    &buffer[..end]
}

fn incomplete_line_warning(path: &Path, line: usize, reason: &str) -> String {
    format!(
        "Ignoring incomplete final record at {}:{} ({reason})",
        path.display(),
        line
    )
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::record::{ConnectionType, Direction, RecordState, RequestData, Timing};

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

    fn write_lines(data_dir: &DataDir, mode: AccessMode, lines: &[SessionLine]) {
        fs::create_dir_all(data_dir.sessions_dir()).unwrap();
        let content = lines
            .iter()
            .map(|line| serde_json::to_string(line).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(current_session_file(data_dir, mode), content).unwrap();
    }

    #[test]
    fn system_and_ip_sessions_are_separate_files() {
        let data_dir = DataDir::new("/tmp/reqlog-test");
        let system = current_session_file(&data_dir, AccessMode::System);
        let ip = current_session_file(&data_dir, AccessMode::Ip);

        assert_eq!(
            system,
            PathBuf::from("/tmp/reqlog-test/sessions/system.jsonl")
        );
        assert_eq!(ip, PathBuf::from("/tmp/reqlog-test/sessions/ip.jsonl"));
        assert_ne!(system, ip);
    }

    #[test]
    fn summaries_are_read_in_session_order() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        write_lines(
            &data_dir,
            AccessMode::System,
            &[
                SessionLine::Session {
                    version: SESSION_FORMAT_VERSION,
                    mode: AccessMode::System,
                },
                SessionLine::Record {
                    record: Box::new(record("first")),
                },
                SessionLine::Record {
                    record: Box::new(record("second")),
                },
            ],
        );

        let read = read_summaries(&data_dir, AccessMode::System).unwrap();

        assert!(read.file_exists);
        assert_eq!(read.value.len(), 2);
        assert_eq!(read.value[0].id, "first");
        assert_eq!(read.value[1].id, "second");
        assert!(read.warnings.is_empty());
    }

    #[test]
    fn missing_file_is_an_empty_result() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));

        let read = read_summaries(&data_dir, AccessMode::System).unwrap();

        assert!(!read.file_exists);
        assert!(read.value.is_empty());
    }

    #[test]
    fn mode_mismatch_is_an_error() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        write_lines(
            &data_dir,
            AccessMode::System,
            &[SessionLine::Session {
                version: SESSION_FORMAT_VERSION,
                mode: AccessMode::Ip,
            }],
        );

        let error = read_summaries(&data_dir, AccessMode::System).unwrap_err();

        assert!(matches!(error, SessionError::ModeMismatch { .. }));
    }

    #[test]
    fn unsupported_version_is_an_error() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        write_lines(
            &data_dir,
            AccessMode::System,
            &[SessionLine::Session {
                version: SESSION_FORMAT_VERSION + 1,
                mode: AccessMode::System,
            }],
        );

        let error = read_summaries(&data_dir, AccessMode::System).unwrap_err();

        assert!(matches!(error, SessionError::UnsupportedVersion { .. }));
    }

    #[test]
    fn corrupt_complete_line_is_an_error() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        fs::create_dir_all(data_dir.sessions_dir()).unwrap();
        let header = serde_json::to_string(&SessionLine::Session {
            version: SESSION_FORMAT_VERSION,
            mode: AccessMode::System,
        })
        .unwrap();
        fs::write(
            current_session_file(&data_dir, AccessMode::System),
            format!("{header}\nnot-json\n"),
        )
        .unwrap();

        let error = read_summaries(&data_dir, AccessMode::System).unwrap_err();

        assert!(matches!(error, SessionError::Line { line: 2, .. }));
    }

    #[test]
    fn incomplete_tail_is_a_warning_and_keeps_earlier_records() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        fs::create_dir_all(data_dir.sessions_dir()).unwrap();
        let header = serde_json::to_string(&SessionLine::Session {
            version: SESSION_FORMAT_VERSION,
            mode: AccessMode::System,
        })
        .unwrap();
        let first = serde_json::to_string(&SessionLine::Record {
            record: Box::new(record("first")),
        })
        .unwrap();
        fs::write(
            current_session_file(&data_dir, AccessMode::System),
            format!("{header}\n{first}\n{{\"type\":\"record\""),
        )
        .unwrap();

        let read = read_summaries(&data_dir, AccessMode::System).unwrap();

        assert_eq!(read.value.len(), 1);
        assert_eq!(read.value[0].id, "first");
        assert_eq!(read.warnings.len(), 1);
        assert!(read.warnings[0].contains("incomplete final record"));
    }

    #[test]
    fn record_can_be_found_by_id() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        write_lines(
            &data_dir,
            AccessMode::System,
            &[
                SessionLine::Session {
                    version: SESSION_FORMAT_VERSION,
                    mode: AccessMode::System,
                },
                SessionLine::Record {
                    record: Box::new(record("first")),
                },
                SessionLine::Record {
                    record: Box::new(record("second")),
                },
            ],
        );

        let read = read_record(&data_dir, AccessMode::System, "second").unwrap();

        assert_eq!(
            read.value.map(|record| record.id),
            Some("second".to_owned())
        );
    }

    #[test]
    fn later_snapshots_replace_earlier_records() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        let mut completed = record("first");
        completed.state = RecordState::Completed;
        write_lines(
            &data_dir,
            AccessMode::System,
            &[
                SessionLine::Session {
                    version: SESSION_FORMAT_VERSION,
                    mode: AccessMode::System,
                },
                SessionLine::Record {
                    record: Box::new(record("first")),
                },
                SessionLine::Record {
                    record: Box::new(record("second")),
                },
                SessionLine::Record {
                    record: Box::new(completed),
                },
            ],
        );

        let summaries = read_summaries(&data_dir, AccessMode::System).unwrap();
        let records = read_records(&data_dir, AccessMode::System).unwrap();

        assert_eq!(summaries.value.len(), 2);
        assert_eq!(summaries.value[0].id, "first");
        assert_eq!(summaries.value[0].state, RecordState::Completed);
        assert_eq!(summaries.value[1].id, "second");
        assert_eq!(records.value[0].state, RecordState::Completed);
    }

    #[test]
    fn current_session_pointer_selects_a_session_id_file() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        data_dir.ensure_layout().unwrap();
        data_dir.ensure_sessions_dir().unwrap();
        compact_session(&data_dir, AccessMode::System, &[record("legacy")]).unwrap();
        let first = new_session_id();
        let first_path = session_file(&data_dir, &first);
        compact_session_file(&first_path, AccessMode::System, &[record("first")]).unwrap();
        set_current_session(&data_dir, AccessMode::System, &first).unwrap();

        let first_read = read_summaries(&data_dir, AccessMode::System).unwrap();
        assert_eq!(first_read.value.len(), 1);
        assert_eq!(first_read.value[0].id, "first");

        let second = new_session_id();
        let second_path = session_file(&data_dir, &second);
        compact_session_file(&second_path, AccessMode::System, &[]).unwrap();
        set_current_session(&data_dir, AccessMode::System, &second).unwrap();

        let second_read = read_summaries(&data_dir, AccessMode::System).unwrap();
        assert!(second_read.value.is_empty());
        assert!(first_path.is_file());
        assert!(current_session_file(&data_dir, AccessMode::System).is_file());
    }

    #[test]
    fn missing_pointer_target_is_an_error() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        data_dir.ensure_layout().unwrap();
        set_current_session(&data_dir, AccessMode::Ip, &new_session_id()).unwrap();

        let error = read_summaries(&data_dir, AccessMode::Ip).unwrap_err();

        assert!(matches!(error, SessionError::MissingCurrent { .. }));
    }

    #[test]
    fn reads_an_arbitrary_session_file_and_returns_its_mode() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("saved.jsonl");
        compact_session_file(&path, AccessMode::Ip, &[record("first")]).unwrap();

        let read = read_session_file(&path).unwrap();

        assert!(read.file_exists);
        assert!(read.warnings.is_empty());
        assert_eq!(read.value.0, AccessMode::Ip);
        assert_eq!(read.value.1.len(), 1);
        assert_eq!(read.value.1[0].id, "first");
    }

    #[test]
    fn load_session_selector_accepts_id_prefix_latest_and_paths() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        data_dir.ensure_sessions_dir().unwrap();
        let first = "11111111-1111-4111-8111-111111111111";
        let second = "22222222-2222-4222-8222-222222222222";
        let first_path = session_file(&data_dir, first);
        let second_path = session_file(&data_dir, second);
        compact_session_file(&first_path, AccessMode::Ip, &[]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        compact_session_file(&second_path, AccessMode::Ip, &[]).unwrap();

        assert_eq!(
            resolve_load_session(&data_dir, Path::new(first)).unwrap(),
            first_path
        );
        assert_eq!(
            resolve_load_session(&data_dir, Path::new("11111111")).unwrap(),
            first_path
        );
        assert_eq!(
            resolve_load_session(&data_dir, Path::new("22222222.jsonl")).unwrap(),
            second_path
        );
        assert_eq!(
            resolve_load_session(&data_dir, Path::new("latest")).unwrap(),
            second_path
        );
        let direct = temporary.path().join("direct.jsonl");
        compact_session_file(&direct, AccessMode::System, &[]).unwrap();
        assert_eq!(resolve_load_session(&data_dir, &direct).unwrap(), direct);
    }

    #[test]
    fn ambiguous_load_session_prefix_is_an_error() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));
        data_dir.ensure_sessions_dir().unwrap();
        for id in [
            "aaaaaaaa-1111-4111-8111-111111111111",
            "aaaaaaaa-2222-4222-8222-222222222222",
        ] {
            compact_session_file(&session_file(&data_dir, id), AccessMode::Ip, &[]).unwrap();
        }

        let error = resolve_load_session(&data_dir, Path::new("aaaaaaaa")).unwrap_err();

        assert!(matches!(error, SessionError::AmbiguousSession { .. }));
    }

    #[test]
    fn latest_load_session_without_saved_sessions_is_an_error() {
        let temporary = tempfile::tempdir().unwrap();
        let data_dir = DataDir::new(crate::config::paths::data_dir_path_in(temporary.path()));

        let error = resolve_load_session(&data_dir, Path::new("latest")).unwrap_err();

        assert!(matches!(error, SessionError::NoSavedSessions { .. }));
        assert_eq!(
            resolve_load_session(&data_dir, Path::new("missing")).unwrap(),
            data_dir.sessions_dir().join("missing.jsonl")
        );
    }
}
