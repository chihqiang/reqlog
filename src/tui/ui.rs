use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Wrap};

use super::app::{App, GuideInfo, View};
use super::detail::DetailPane;
use super::detail_style;
use crate::record::{RecordState, RecordSummary};

/// 刷新应用状态，并按当前视图布局绘制状态栏、主内容区（引导、列表或详情）和底部栏。
pub(crate) fn draw(frame: &mut Frame<'_>, app: &mut App) {
    app.refresh();
    app.refresh_detail();
    let area = frame.area();
    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(3),
    ])
    .split(area);

    draw_status(frame, chunks[0], app);
    match app.view {
        View::Guide => {
            if let Some(guide) = &app.guide {
                draw_guide(frame, chunks[1], guide);
            }
        }
        View::List => {
            let filter_label = app.filter_label();
            let has_records = !app.session.is_empty();
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray))
                .title(Span::styled(
                    format!(" Requests ({}) ", app.rows.len()),
                    Style::default()
                        .fg(Color::LightCyan)
                        .add_modifier(Modifier::BOLD),
                ));
            let inner = block.inner(chunks[1]);
            frame.render_widget(block, chunks[1]);
            draw_list(
                frame,
                inner,
                &app.rows,
                &mut app.table_state,
                has_records,
                &filter_label,
            );
        }
        View::Detail => {
            draw_detail(frame, chunks[1], app);
        }
    }
    draw_footer(frame, chunks[2], app);
}

/// 绘制顶部状态栏，显示模式、监听地址、录制状态、筛选或搜索条件及系统代理状态，并截断超出宽度的部分。
fn draw_status(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let bar = Style::default().bg(Color::Indexed(236)).fg(Color::White);
    let (recording_text, recording_style) = if app.session.recording() {
        (
            "recording",
            bar.fg(Color::LightGreen).add_modifier(Modifier::BOLD),
        )
    } else {
        ("paused", bar.fg(Color::Yellow))
    };
    let prefix = format!("mode:{} | {} | ", app.mode, app.listen_label);
    let suffix = app
        .system_proxy_status
        .as_ref()
        .map(|status| format!(" | sysproxy:{status}"))
        .unwrap_or_default();
    let variable_width = (area.width as usize).saturating_sub(
        prefix.chars().count() + recording_text.chars().count() + suffix.chars().count(),
    );
    let filter_label = app.filter_label();
    let search = app.search_text.trim();
    let tail_plain = if search.is_empty() {
        format!(" | filter:{filter_label}")
    } else {
        format!(" | search:{search} | filter:{filter_label}")
    };
    let tail = truncate_display(&tail_plain, variable_width);
    let line = Line::from(vec![
        Span::styled(
            prefix,
            bar.fg(Color::LightCyan).add_modifier(Modifier::BOLD),
        ),
        Span::styled(recording_text, recording_style),
        Span::styled(tail, bar),
        Span::styled(suffix, bar.fg(Color::LightBlue)),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn truncate_display(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if text.chars().count() <= width {
        return text.to_owned();
    }
    if width == 1 {
        return "…".to_owned();
    }
    let mut truncated = text.chars().take(width - 1).collect::<String>();
    truncated.push('…');
    truncated
}

/// 绘制请求列表：无匹配记录时显示提示，否则构建带方法、状态、连接类型和尺寸样式的表格。
fn draw_list(
    frame: &mut Frame<'_>,
    area: Rect,
    rows: &[RecordSummary],
    state: &mut TableState,
    has_records: bool,
    filter_label: &str,
) {
    if rows.is_empty() {
        let message = if has_records && filter_label != "<none>" {
            "No records match the filter."
        } else {
            "No records to show. Press r to toggle recording."
        };
        frame.render_widget(
            Paragraph::new(message)
                .style(Style::default().fg(Color::DarkGray))
                .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }

    let header = Row::new(vec![
        "METHOD", "TARGET", "STATUS", "STATE", "CONNECT", "DURATION", "SIZE",
    ])
    .style(
        Style::default()
            .fg(Color::LightCyan)
            .add_modifier(Modifier::BOLD),
    );
    let table_rows = rows.iter().map(|row| {
        let status = match row.status {
            Some(status) => Cell::from(Line::from(Span::styled(
                status.to_string(),
                status_style(status),
            ))),
            None => Cell::from(Line::from(Span::styled("-", dim_style()))),
        };
        let (duration, duration_style) = match row.duration_ms {
            Some(duration) => (format!("{duration}ms"), Style::default().fg(Color::Gray)),
            None => ("-".to_owned(), dim_style()),
        };
        let (size, size_style) = match row.response_size {
            Some(size) => (format_size(size), Style::default().fg(Color::Gray)),
            None => ("-".to_owned(), dim_style()),
        };
        Row::new(vec![
            Cell::from(Line::from(Span::styled(
                row.method.clone(),
                method_style(&row.method),
            ))),
            Cell::from(row.target.clone()),
            status,
            Cell::from(Line::from(Span::styled(
                row.state.to_string(),
                state_style(row.state),
            ))),
            Cell::from(Line::from(Span::styled(
                row.connection_type.to_string(),
                if row.connection_type.to_string() == "Tunnel" {
                    Style::default().fg(Color::Yellow)
                } else {
                    Style::default().fg(Color::Gray)
                },
            ))),
            Cell::from(Line::from(Span::styled(duration, duration_style))),
            Cell::from(Line::from(Span::styled(size, size_style))),
        ])
    });
    let table = Table::new(
        table_rows,
        [
            Constraint::Length(7),
            Constraint::Min(12),
            Constraint::Length(6),
            Constraint::Length(9),
            Constraint::Length(8),
            Constraint::Length(9),
            Constraint::Length(8),
        ],
    )
    .header(header)
    .column_spacing(1)
    .highlight_symbol("> ")
    .row_highlight_style(
        Style::default()
            .bg(Color::Indexed(24))
            .fg(Color::White)
            .add_modifier(Modifier::BOLD),
    );
    frame.render_stateful_widget(table, area, state);
}

fn method_style(method: &str) -> Style {
    let color = match method {
        "GET" => Color::LightCyan,
        "POST" => Color::LightGreen,
        "PUT" => Color::LightYellow,
        "PATCH" => Color::LightMagenta,
        "DELETE" => Color::LightRed,
        "OPTIONS" => Color::LightBlue,
        _ => Color::Gray,
    };
    Style::default().fg(color).add_modifier(Modifier::BOLD)
}

fn status_style(status: u16) -> Style {
    let color = match status {
        200..=299 => Color::LightGreen,
        300..=399 => Color::LightYellow,
        400..=499 => Color::LightRed,
        500..=599 => Color::Red,
        _ => Color::Gray,
    };
    Style::default().fg(color)
}

fn state_style(state: RecordState) -> Style {
    Style::default().fg(match state {
        RecordState::Completed => Color::LightGreen,
        RecordState::Pending => Color::Yellow,
        RecordState::Error => Color::LightRed,
    })
}

fn dim_style() -> Style {
    Style::default().fg(Color::DarkGray)
}

/// 绘制详情视图的标签栏、边框和当前面板内容；出错时显示错误文本，否则显示带搜索高亮的滚动正文。
fn draw_detail(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let chunks = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).split(area);
    draw_detail_tabs(frame, chunks[0], app);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));
    let inner = block.inner(chunks[1]);
    frame.render_widget(block, chunks[1]);
    let paragraph = if let Some(error) = &app.detail_error {
        Paragraph::new(error.as_str())
            .style(Style::default().fg(Color::Red))
            .wrap(Wrap { trim: false })
    } else {
        let text = detail_text_with_search(&app.detail_text, &app.search_text);
        Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .scroll((app.detail_scroll, 0))
    };
    frame.render_widget(paragraph, inner);
}

fn detail_text_with_search(text: &str, search: &str) -> Text<'static> {
    detail_style::styled_detail_text(text, search)
}

/// 绘制详情标签栏，并高亮当前面板。
fn draw_detail_tabs(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let mut spans = Vec::new();
    for pane in DetailPane::ALL {
        let active = pane == app.detail_pane;
        spans.push(Span::styled(
            format!(" {} ", pane.title()),
            if active {
                Style::default()
                    .bg(Color::Cyan)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::DarkGray)
            },
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// 根据终端尺寸将二维码与引导文本并排或上下排列，空间不足时仅绘制文本。
fn draw_guide(frame: &mut Frame<'_>, area: Rect, guide: &GuideInfo) {
    let qr_width = guide
        .qr_lines
        .iter()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0)
        .min(u16::MAX as usize) as u16;
    let qr_height = guide.qr_lines.len().min(u16::MAX as usize) as u16;
    let qr_present = !guide.qr_lines.is_empty() && qr_width > 0;
    let side_by_side =
        qr_present && area.width >= qr_width.saturating_add(24) && area.height >= qr_height;
    let stacked = qr_present
        && !side_by_side
        && area.width >= qr_width
        && area.height >= qr_height.saturating_add(8);
    let qr_fits = side_by_side || stacked;
    let text = guide_text(guide, qr_present && !qr_fits);

    if side_by_side {
        let panels =
            Layout::horizontal([Constraint::Min(20), Constraint::Length(qr_width)]).split(area);
        frame.render_widget(
            Paragraph::new(Text::from(text)).wrap(Wrap { trim: false }),
            panels[0],
        );
        frame.render_widget(
            Paragraph::new(guide.qr_lines.join("\n")),
            Rect {
                x: panels[1].x,
                y: panels[1].y,
                width: qr_width,
                height: qr_height.min(panels[1].height),
            },
        );
    } else if stacked {
        let panels =
            Layout::vertical([Constraint::Min(4), Constraint::Length(qr_height)]).split(area);
        frame.render_widget(
            Paragraph::new(Text::from(text)).wrap(Wrap { trim: false }),
            panels[0],
        );
        frame.render_widget(Paragraph::new(guide.qr_lines.join("\n")), panels[1]);
    } else {
        frame.render_widget(
            Paragraph::new(Text::from(text)).wrap(Wrap { trim: false }),
            area,
        );
    }
}

/// 构建 IP 模式引导的行文本，包括地址、CA 与 HTTP/3 链接、操作步骤、警告和二维码无法显示的提示。
fn guide_text(guide: &GuideInfo, qr_does_not_fit: bool) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(Span::styled(
            "IP mode connection guide",
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(format!("Proxy address: {}", guide.proxy_label)),
        Line::from(guide.proxy_usage.clone()),
    ];
    if let Some(socks_label) = &guide.socks_label {
        lines.push(Line::from(format!("SOCKS5 proxy address: {socks_label}")));
    }
    if let Some(url) = &guide.ca_url {
        lines.push(Line::from(format!("CA download page: {url}")));
    } else {
        lines.push(Line::from("CA download page: unavailable"));
    }
    if let Some(error) = &guide.ca_error {
        lines.push(Line::from(format!("CA service error: {error}")));
    }
    if let Some(url) = &guide.http3_url {
        lines.push(Line::from(format!(
            "HTTP/3 (QUIC): {url} (requires trusted reqlog CA)"
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from("Steps:"));
    lines.push(Line::from(
        "  1. Put the client on the same network as this machine.",
    ));
    lines.push(Line::from(
        "  2. Configure the proxy settings shown above when needed.",
    ));
    lines.push(Line::from(
        "  3. Download and trust the reqlog CA certificate.",
    ));
    lines.push(Line::from(
        "     iOS only: Settings > General > About > Certificate Trust Settings > enable reqlog CA.",
    ));
    lines.push(Line::from("  4. Press Enter to open the request list."));
    if !guide.warnings.is_empty() {
        lines.push(Line::from(""));
        for warning in &guide.warnings {
            lines.push(Line::from(format!("Warning: {warning}")));
        }
    }
    if qr_does_not_fit {
        lines.push(Line::from(""));
        lines.push(Line::from(
            "Warning: the QR code does not fit in this terminal; use the URL above.",
        ));
    }
    lines
}

/// 绘制底部栏，显示清空确认、筛选或搜索编辑提示或当前视图的快捷键，并附带最近两条消息。
fn draw_footer(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let mut recent = app.messages.recent(2);
    let latest = recent.pop().unwrap_or_default();
    let older = recent.pop().unwrap_or_default();
    let (first, first_style, second, third) = if app.confirm_clear {
        (
            "Clear current session? Press y to confirm or n/Esc to cancel.".to_owned(),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
            older,
            latest,
        )
    } else if app.filter_editing {
        (
            format!("Filter: {}█", app.filter_text),
            Style::default()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
            "Enter keep | Esc clear".to_owned(),
            latest,
        )
    } else if app.search_editing {
        (
            format!("Search: {}█", app.search_text),
            Style::default()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
            "Enter apply | Esc clear".to_owned(),
            latest,
        )
    } else {
        let help = match app.view {
            View::Guide => "Enter continue  q quit  r record  x clear  / filter".to_owned(),
            View::List => {
                "q quit r record x clear c clear-screen s search / filter Enter open ↑↓ PgUp/PgDn"
                    .to_owned()
            }
            View::Detail => {
                let search = app.search_text.trim();
                if search.is_empty() {
                    "q quit Esc back Tab/←→ tab s search r record x clear c clear-screen ↑↓ PgUp/PgDn"
                        .to_owned()
                } else {
                    format!("Search: {search}  n/N next  s edit  Esc back")
                }
            }
        };
        (help, Style::default().fg(Color::Gray), older, latest)
    };
    let first = truncate_display(&first, area.width as usize);
    let text = Text::from(vec![
        Line::from(Span::styled(first, first_style)),
        Line::from(Span::styled(second, Style::default().fg(Color::Yellow))),
        Line::from(Span::styled(third, Style::default().fg(Color::Yellow))),
    ]);
    frame.render_widget(Paragraph::new(text), area);
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::config::AccessMode;
    use crate::record::{ConnectionType, Direction, Record, RecordState, RequestData, Timing};
    use crate::session::{LiveSession, RuntimeMessages};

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

    fn screen_text(terminal: &Terminal<TestBackend>) -> String {
        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                if let Some(cell) = buffer.cell((x, y)) {
                    text.push_str(cell.symbol());
                }
            }
            text.push('\n');
        }
        text
    }

    fn app_with_record() -> App {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        session
            .start_record(record("record", "POST", "http://example.com/path"))
            .unwrap();
        App::new(
            AccessMode::System,
            "127.0.0.1:28600".to_owned(),
            session,
            RuntimeMessages::new(),
            None,
            Some("reqlog".to_owned()),
        )
    }

    #[test]
    fn status_bar_keeps_all_fields_at_eighty_columns() {
        let mut app = app_with_record();
        app.filter_text = "method:POST".to_owned();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        let text = screen_text(&terminal);
        let first_line = text.lines().next().unwrap();
        assert!(first_line.contains("mode:system"));
        assert!(first_line.contains("127.0.0.1:28600"));
        assert!(first_line.contains("recording"));
        assert!(first_line.contains("filter:method:POST"));
        assert!(first_line.contains("sysproxy:reqlog"));
    }

    #[test]
    fn status_bar_truncates_only_the_filter() {
        let mut app = app_with_record();
        app.filter_text = format!("url:{}", "x".repeat(100));
        app.refresh();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        let text = screen_text(&terminal);
        let first_line = text.lines().next().unwrap();
        assert!(first_line.contains("filter:url:"));
        assert!(first_line.contains('…'));
        assert!(first_line.contains("sysproxy:reqlog"));
    }

    #[test]
    fn status_bar_shows_an_active_search() {
        let mut app = app_with_record();
        app.search_text = "example.com".to_owned();
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();

        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        let text = screen_text(&terminal);
        let first_line = text.lines().next().unwrap();
        assert!(first_line.contains("search:example.com"));
        assert!(first_line.contains("filter:"));
    }

    #[test]
    fn detail_view_shows_tabs_and_switches_to_the_structured_pane() {
        let mut app = app_with_record();
        app.refresh();
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = screen_text(&terminal);
        assert!(text.contains("Overview"));
        assert!(text.contains("Request"));
        assert!(text.contains("Response"));
        assert!(text.contains("Structured"));
        assert!(text.contains("Record: record"));

        for _ in 0..3 {
            app.handle_key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Tab,
                crossterm::event::KeyModifiers::NONE,
            ));
        }
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = screen_text(&terminal);
        assert!(text.contains("Request body: none"));
        assert!(text.contains("not received"));
    }

    #[test]
    fn detail_search_highlights_the_matching_text() {
        let text = detail_text_with_search("hello World", "world");
        let spans = &text.lines[0].spans;
        assert!(
            spans.iter().any(
                |span| span.content.as_ref() == "World" && span.style.bg == Some(Color::Yellow)
            )
        );
    }

    #[test]
    fn detail_view_applies_semantic_colors_to_the_rendered_buffer() {
        let mut app = app_with_record();
        app.refresh();
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        let buffer = terminal.backend().buffer();
        let text = screen_text(&terminal);
        let (row, column) = text
            .lines()
            .enumerate()
            .find_map(|(row, line)| {
                line.find("Timeline")
                    .map(|column| (row as u16, column as u16))
            })
            .expect("the overview should contain a Timeline heading");
        let cell = buffer
            .cell((column, row))
            .expect("the heading cell should exist");
        assert_eq!(cell.style().fg, Some(Color::LightCyan));
    }

    #[test]
    fn guide_shows_the_proxy_url_and_warning() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            false,
            None,
            RuntimeMessages::new(),
        ));
        let guide = GuideInfo {
            proxy_label: "192.168.1.5:28602".to_owned(),
            proxy_usage: "Open http://192.168.1.5:28602/ from the client directly; no proxy setting is needed.".to_owned(),
            socks_label: Some("192.168.1.5:28603".to_owned()),
            http3_url: Some("https://192.168.1.5:28602/".to_owned()),
            ca_url: Some("http://192.168.1.5:28604/".to_owned()),
            qr_lines: vec!["##".to_owned()],
            warnings: vec!["The IP-mode proxy has no authentication.".to_owned()],
            ca_error: None,
        };
        let mut app = App::new(
            AccessMode::Ip,
            "0.0.0.0:28602".to_owned(),
            session,
            RuntimeMessages::new(),
            Some(guide),
            None,
        );
        let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();

        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        let text = screen_text(&terminal);
        assert!(text.contains("IP mode connection guide"));
        assert!(text.contains("192.168.1.5:28602"));
        assert!(text.contains("SOCKS5 proxy address: 192.168.1.5:28603"));
        assert!(text.contains("http://192.168.1.5:28604/"));
        assert!(text.contains("HTTP/3 (QUIC): https://192.168.1.5:28602/"));
        assert!(text.contains("Warning:"));
    }
}
