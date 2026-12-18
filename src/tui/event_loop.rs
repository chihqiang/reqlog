use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::event::{self, Event, KeyEventKind};
use ratatui::DefaultTerminal;
use tokio::runtime::Runtime;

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

/// 轮询键盘事件交给 `App` 处理，并约每 50 毫秒重绘一次界面，直到收到退出动作或退出标志。
pub(crate) fn run_event_loop(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    quit: &AtomicBool,
) -> Result<(), TuiError> {
    loop {
        if quit.load(Ordering::Acquire) {
            break;
        }
        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(key)
                    if key.kind == KeyEventKind::Press
                        && app.handle_key(key) == KeyAction::Quit =>
                {
                    break;
                }
                _ => {}
            }
        }
        terminal.draw(|frame| ui::draw(frame, app))?;
    }
    Ok(())
}
