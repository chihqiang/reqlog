use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use crossterm::event::{self, Event, KeyEventKind};
use ratatui::DefaultTerminal;
use tokio::runtime::Runtime;

use crate::config::limits::RESOURCE_SAMPLE_INTERVAL;
use crate::session::RuntimeMessages;
use crate::tui::app::{App, KeyAction};
use crate::tui::ui;

use super::error::TuiError;

/// 在 Unix 上注册 SIGTERM/SIGINT 处理任务，收到信号后置位退出标志；注册失败时通过运行时消息上报。
pub(crate) fn spawn_signal_handler(
    runtime: &Runtime,
    quit: &Arc<AtomicBool>,
    messages: &RuntimeMessages,
) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let quit = Arc::clone(quit);
        let messages = messages.clone();
        runtime.spawn(async move {
            let mut terminate = match signal(SignalKind::terminate()) {
                Ok(signal) => signal,
                Err(error) => {
                    messages.push(format!("Failed to register the SIGTERM handler: {error}"));
                    return;
                }
            };
            let mut interrupt = match signal(SignalKind::interrupt()) {
                Ok(signal) => signal,
                Err(error) => {
                    messages.push(format!("Failed to register the SIGINT handler: {error}"));
                    return;
                }
            };
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
            quit.store(true, Ordering::Release);
        });
    }
    #[cfg(not(unix))]
    {
        let _ = (runtime, quit, messages);
    }
}

/// 轮询键盘事件交给 `App` 处理，仅在界面状态或会话数据变化时重绘，直到收到退出动作或退出标志。
pub(crate) fn run_event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    quit: &AtomicBool,
) -> Result<(), TuiError> {
    let mut dirty = true;
    let mut last_revisions = (u64::MAX, u64::MAX, u64::MAX);
    let mut next_resource_refresh = Instant::now() + RESOURCE_SAMPLE_INTERVAL;
    loop {
        if quit.load(Ordering::Acquire) {
            break;
        }
        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    match app.handle_key(key) {
                        KeyAction::Quit => break,
                        KeyAction::CopyCurl(command) => match write_clipboard(&command) {
                            Ok(()) => app.messages.push("Copied curl command".to_owned()),
                            Err(error) => {
                                app.messages
                                    .push(format!("Failed to copy curl command: {error}"));
                            }
                        },
                        KeyAction::CopyText { text, notice } => match write_clipboard(&text) {
                            Ok(()) => app.messages.push(notice),
                            Err(error) => {
                                app.messages.push(format!("Failed to copy: {error}"));
                            }
                        },
                        KeyAction::Continue => {}
                    }
                    dirty = true;
                }
                Event::Paste(text) => {
                    if app.handle_paste(&text) {
                        dirty = true;
                    }
                }
                Event::Resize(_, _) => dirty = true,
                _ => {}
            }
        }
        let now = Instant::now();
        if now >= next_resource_refresh {
            app.refresh_resources();
            next_resource_refresh = now + RESOURCE_SAMPLE_INTERVAL;
            if app.show_stats {
                dirty = true;
            }
        }
        let revisions = app.data_revision();
        if dirty || revisions != last_revisions {
            terminal.draw(|frame| ui::draw(frame, app))?;
            dirty = false;
            last_revisions = revisions;
        }
    }
    Ok(())
}

/// 生成 OSC 52 剪贴板序列，使复制操作在 SSH 等远程终端中也可用。
fn clipboard_sequence(text: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    format!("\x1b]52;c;{encoded}\x07")
}

/// 写入系统剪贴板：本地会话优先尝试系统命令，SSH/mosh 等远程会话或无可用命令时回退 OSC 52。
fn write_clipboard(text: &str) -> std::io::Result<()> {
    if !remote_session() && write_native_clipboard(text) {
        return Ok(());
    }
    let mut stdout = std::io::stdout();
    stdout.write_all(clipboard_sequence(text).as_bytes())?;
    stdout.flush()
}

fn remote_session() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some()
        || std::env::var_os("SSH_TTY").is_some()
        || std::env::var_os("MOSH_CONNECTION").is_some()
}

fn write_native_clipboard(text: &str) -> bool {
    #[cfg(target_os = "macos")]
    const CANDIDATES: &[(&str, &[&str])] = &[("pbcopy", &[])];
    #[cfg(all(unix, not(target_os = "macos")))]
    const CANDIDATES: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];
    #[cfg(not(unix))]
    const CANDIDATES: &[(&str, &[&str])] = &[];

    for &(program, args) in CANDIDATES {
        let Ok(mut child) = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            continue;
        };
        let written = child
            .stdin
            .take()
            .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
        let succeeded = child.wait().is_ok_and(|status| status.success());
        if written && succeeded {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_sequence_encodes_text_as_osc52() {
        assert_eq!(
            clipboard_sequence("https://example.com/"),
            "\x1b]52;c;aHR0cHM6Ly9leGFtcGxlLmNvbS8=\x07"
        );
    }
}
