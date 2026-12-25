use std::sync::Arc;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::app::{App, GuideInfo, GuideQrTarget, View};
use super::detail::DetailPane;
use super::detail_style;
use super::export::ExportAction;
use super::resources::{ResourceStats, percent};
use super::theme::{
    dim_style, duration_style, list_search_style, method_style, state_style, status_style,
};
use crate::defs::AccessMode;
use crate::defs::ContentKind;
use crate::defs::limits::{SLOW_REQUEST_MS, VERY_SLOW_REQUEST_MS};
use crate::proxy::ProxyActivitySnapshot;
use crate::record::{ConnectionType, RecordSummary};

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
            draw_guide(frame, chunks[1], app);
        }
        View::List => {
            let has_records = !app.session.is_empty();
            let total = app.session.len();
            let filter_active = !app.filter.is_empty() || !app.search.text.trim().is_empty();
            let selected_position = if app.rows.is_empty() {
                0
            } else {
                app.table_state
                    .selected()
                    .map_or(0, |index| index.min(app.rows.len() - 1) + 1)
            };
            let mut title = format!(" Requests {selected_position}/{}", app.rows.len());
            if filter_active {
                title.push_str(&format!(" ({}/{total})", app.rows.len()));
            }
            let mut title_parts = vec![title];
            if let Some(sort) = app.list_sort.label() {
                title_parts.push(sort.to_owned());
            }
            title_parts.push(if app.follow_active() {
                "follow".to_owned()
            } else {
                "frozen".to_owned()
            });
            let title = format!(" {} ", title_parts.join(" · "));
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::DarkGray))
                .title(Span::styled(
                    title,
                    Style::default()
                        .fg(Color::LightCyan)
                        .add_modifier(Modifier::BOLD),
                ));
            let inner = block.inner(chunks[1]);
            frame.render_widget(block, chunks[1]);
            app.list_page_size = usize::from(inner.height.saturating_sub(1).max(1));
            let search_query = app.list_highlight_query().cloned();
            draw_list(
                frame,
                inner,
                &app.rows,
                &mut app.table_state,
                has_records,
                filter_active,
                search_query.as_ref(),
            );
        }
        View::Detail => {
            draw_detail(frame, chunks[1], app);
        }
    }
    draw_footer(frame, chunks[2], app);
    if app.show_stats {
        draw_stats(frame, area, app);
    }
    if let Some(selected) = app.export_menu {
        draw_export_menu(frame, area, selected);
    }
    if app.show_help {
        draw_help(frame, area);
    }
}

/// 绘制顶部状态栏，显示模式、监听地址、录制状态、IP 模式客户端连通性、筛选或搜索条件及系统代理状态，并截断超出宽度的部分。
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
    let sysproxy_suffix = app
        .system_proxy_status
        .as_ref()
        .map(|status| format!(" | sysproxy:{status}"))
        .unwrap_or_default();
    let width = usize::from(area.width);
    let prefix_width = UnicodeWidthStr::width(prefix.as_str());
    let recording_width = UnicodeWidthStr::width(recording_text);
    let sysproxy_width = UnicodeWidthStr::width(sysproxy_suffix.as_str());
    let snapshot = app.activity.snapshot();
    let activity_suffix = if app.mode == AccessMode::Ip {
        let full = activity_status(&snapshot, false);
        let short = activity_status(&snapshot, true);
        let full_suffix = format!(" | {full}");
        let short_suffix = format!(" | {short}");
        let base_width = prefix_width + recording_width + sysproxy_width;
        if base_width + UnicodeWidthStr::width(full_suffix.as_str()) <= width {
            full_suffix
        } else if base_width + UnicodeWidthStr::width(short_suffix.as_str()) <= width {
            short_suffix
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    let suffix = format!("{activity_suffix}{sysproxy_suffix}");
    let suffix_width = UnicodeWidthStr::width(suffix.as_str());
    let fixed_width = prefix_width + recording_width + suffix_width;
    let variable_width = width.saturating_sub(fixed_width);
    let filter_label = app.filter_label();
    let search = app.search.text.trim();
    let tail_plain = if search.is_empty() {
        format!(" | filter:{filter_label}")
    } else {
        format!(
            " | search:{search}{} | filter:{filter_label}",
            app.search.flags_label()
        )
    };
    let tail = if UnicodeWidthStr::width(tail_plain.as_str()) <= variable_width {
        tail_plain
    } else {
        truncate_display(&tail_plain, variable_width)
    };
    let prefix = if fixed_width <= width {
        prefix
    } else {
        truncate_display(
            &prefix,
            width.saturating_sub(recording_width + suffix_width),
        )
    };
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

fn activity_status(activity: &ProxyActivitySnapshot, compact: bool) -> String {
    let total = activity
        .forward_requests
        .saturating_add(activity.socks_connections)
        .saturating_add(activity.ca_requests);
    if total == 0 {
        return "http:0 socks:0 ca:0".to_owned();
    }
    let last = if activity.forward_requests > 0 {
        activity.forward_last.as_deref()
    } else if activity.socks_connections > 0 {
        activity.socks_last.as_deref()
    } else {
        activity.ca_last.as_deref()
    };
    let client = last
        .and_then(|address| address.parse::<std::net::SocketAddr>().ok())
        .map(|address| address.ip().to_string())
        .or_else(|| last.map(str::to_owned))
        .unwrap_or_else(|| "-".to_owned());
    if compact {
        format!("client:{client}")
    } else {
        format!(
            "client:{client} http:{} socks:{} ca:{}",
            activity.forward_requests, activity.socks_connections, activity.ca_requests
        )
    }
}

fn truncate_display(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(text) <= width {
        return text.to_owned();
    }
    if width == 1 {
        return "…".to_owned();
    }
    let mut truncated = String::new();
    let mut used = 0;
    for character in text.chars() {
        let character_width = UnicodeWidthChar::width(character).unwrap_or(0);
        if used + character_width > width - 1 {
            break;
        }
        truncated.push(character);
        used += character_width;
    }
    truncated.push('…');
    truncated
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListColumn {
    Method,
    Target,
    Status,
    Type,
    State,
    Connect,
    Duration,
    Size,
}

impl ListColumn {
    const fn title(self) -> &'static str {
        match self {
            Self::Method => "METHOD",
            Self::Target => "TARGET",
            Self::Status => "STATUS",
            Self::Type => "TYPE",
            Self::State => "STATE",
            Self::Connect => "CONNECT",
            Self::Duration => "DURATION",
            Self::Size => "SIZE",
        }
    }

    const fn width(self) -> u16 {
        match self {
            Self::Method => 7,
            Self::Target => 12,
            Self::Status => 6,
            Self::Type => 4,
            Self::State => 9,
            Self::Connect => 8,
            Self::Duration => 9,
            Self::Size => 8,
        }
    }

    fn constraint(self) -> Constraint {
        match self {
            Self::Target => Constraint::Min(self.width()),
            _ => Constraint::Length(self.width()),
        }
    }
}

/// 根据可用宽度选择要显示的列表列：始终保留方法、目标与状态，空间足够时依次补充其余列。
fn list_columns(width: u16) -> Vec<ListColumn> {
    let mut columns = vec![ListColumn::Method, ListColumn::Target, ListColumn::Status];
    for optional in [
        ListColumn::Type,
        ListColumn::State,
        ListColumn::Connect,
        ListColumn::Duration,
        ListColumn::Size,
    ] {
        let candidate_width = columns_width(&columns) + usize::from(optional.width()) + 1;
        if candidate_width <= usize::from(width) {
            columns.push(optional);
        }
    }
    columns
}

fn columns_width(columns: &[ListColumn]) -> usize {
    let widths = columns
        .iter()
        .map(|column| usize::from(column.width()))
        .sum::<usize>();
    // One cell of spacing between adjacent columns plus the "> " selection symbol.
    widths + columns.len().saturating_sub(1) + 2
}

/// 计算在给定视口高度下需要渲染的行区间，并把选中行滚动到可见范围内。
fn visible_row_range(len: usize, state: &TableState, height: usize) -> (usize, usize) {
    if len == 0 {
        return (0, 0);
    }
    let last = len - 1;
    let mut start = state.offset().min(last);
    if let Some(selected) = state.selected() {
        start = start.min(selected);
    }
    if height == 0 {
        return (start, start);
    }
    let mut end = start.saturating_add(height).min(len);
    if let Some(selected) = state.selected() {
        let selected = selected.min(last);
        if selected >= end {
            end = selected + 1;
            start = end.saturating_sub(height);
        }
    }
    (start, end)
}

/// 返回列表 TYPE 列按内容类别区分的前景色样式。
fn content_kind_style(kind: ContentKind) -> Style {
    match kind {
        ContentKind::Json => Style::default().fg(Color::LightGreen),
        ContentKind::Xml => Style::default().fg(Color::Yellow),
        ContentKind::Doc => Style::default().fg(Color::LightBlue),
        ContentKind::Form => Style::default().fg(Color::Cyan),
        ContentKind::WebSocket => Style::default()
            .fg(Color::Magenta)
            .add_modifier(Modifier::BOLD),
        ContentKind::Tunnel => Style::default().fg(Color::Yellow),
        ContentKind::Text | ContentKind::Binary => Style::default().fg(Color::Gray),
        ContentKind::Unknown => dim_style(),
    }
}

/// 绘制请求列表：无匹配记录时显示提示，否则构建带方法、状态、内容类型、连接类型和尺寸样式的表格。
fn draw_list(
    frame: &mut Frame<'_>,
    area: Rect,
    rows: &[Arc<RecordSummary>],
    state: &mut TableState,
    has_records: bool,
    filter_active: bool,
    search_query: Option<&super::search::SearchQuery>,
) {
    if rows.is_empty() {
        let message = if has_records && filter_active {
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

    let visible_height = usize::from(area.height.saturating_sub(1));
    let (start, end) = visible_row_range(rows.len(), state, visible_height);
    *state.offset_mut() = start;
    let visible_rows = &rows[start..end];
    let columns = list_columns(area.width);

    let header = Row::new(columns.iter().map(|column| column.title())).style(
        Style::default()
            .fg(Color::LightCyan)
            .add_modifier(Modifier::BOLD),
    );
    let table_rows = visible_rows.iter().map(|row| {
        let cells = columns
            .iter()
            .map(|column| match column {
                ListColumn::Method => Cell::from(highlighted_borrowed_line(
                    row.method.as_str(),
                    method_style(&row.method),
                    search_query,
                )),
                ListColumn::Target => Cell::from(highlighted_borrowed_line(
                    row.target.as_str(),
                    Style::default(),
                    search_query,
                )),
                ListColumn::Status => match row.status {
                    Some(status) => Cell::from(highlighted_owned_line(
                        status.to_string(),
                        status_style(status),
                        search_query,
                    )),
                    None => Cell::from(Line::from(Span::styled("-", dim_style()))),
                },
                ListColumn::Type => Cell::from(highlighted_owned_line(
                    row.content_kind.label().to_owned(),
                    content_kind_style(row.content_kind),
                    search_query,
                )),
                ListColumn::State => Cell::from(highlighted_owned_line(
                    row.state.to_string(),
                    state_style(row.state),
                    search_query,
                )),
                ListColumn::Connect => {
                    let connection_style = if row.connection_type == ConnectionType::Tunnel {
                        Style::default().fg(Color::Yellow)
                    } else {
                        Style::default().fg(Color::Gray)
                    };
                    Cell::from(highlighted_owned_line(
                        row.connection_type.to_string(),
                        connection_style,
                        search_query,
                    ))
                }
                ListColumn::Duration => match row.duration_ms {
                    Some(duration) => Cell::from(highlighted_owned_line(
                        format!("{duration}ms"),
                        duration_style(duration),
                        search_query,
                    )),
                    None => Cell::from(Line::from(Span::styled("-", dim_style()))),
                },
                ListColumn::Size => match row.response_size {
                    Some(size) => Cell::from(highlighted_owned_line(
                        format_size(size),
                        Style::default().fg(Color::Gray),
                        search_query,
                    )),
                    None => Cell::from(Line::from(Span::styled("-", dim_style()))),
                },
            })
            .collect::<Vec<_>>();
        Row::new(cells)
    });
    let table = Table::new(table_rows, columns.iter().map(|column| column.constraint()))
        .header(header)
        .column_spacing(1)
        .highlight_symbol("> ")
        .row_highlight_style(
            Style::default()
                .bg(Color::Indexed(24))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        );
    let mut render_state = TableState::default();
    render_state.select(
        state
            .selected()
            .map(|selected| selected.saturating_sub(start)),
    );
    frame.render_stateful_widget(table, area, &mut render_state);
}

/// 构建借用自记录摘要的列表单元格文本，按搜索查询高亮匹配区间。
fn highlighted_borrowed_line<'a>(
    text: &'a str,
    base_style: Style,
    query: Option<&super::search::SearchQuery>,
) -> Line<'a> {
    let Some(query) = query else {
        return Line::from(Span::styled(text, base_style));
    };
    let ranges = query.find_ranges(text);
    if ranges.is_empty() {
        return Line::from(Span::styled(text, base_style));
    }
    let mut spans = Vec::new();
    let mut cursor = 0;
    for (start, end) in ranges {
        if start > cursor {
            spans.push(Span::styled(&text[cursor..start], base_style));
        }
        spans.push(Span::styled(&text[start..end], list_search_style()));
        cursor = end;
    }
    if cursor < text.len() {
        spans.push(Span::styled(&text[cursor..], base_style));
    }
    Line::from(spans)
}

/// 构建由格式化文本拥有的列表单元格行，无搜索或未命中时直接复用原字符串。
fn highlighted_owned_line(
    text: String,
    base_style: Style,
    query: Option<&super::search::SearchQuery>,
) -> Line<'static> {
    let Some(query) = query else {
        return Line::from(Span::styled(text, base_style));
    };
    let ranges = query.find_ranges(&text);
    if ranges.is_empty() {
        return Line::from(Span::styled(text, base_style));
    }
    let mut spans = Vec::new();
    let mut cursor = 0;
    for (start, end) in ranges {
        if start > cursor {
            spans.push(Span::styled(text[cursor..start].to_owned(), base_style));
        }
        spans.push(Span::styled(
            text[start..end].to_owned(),
            list_search_style(),
        ));
        cursor = end;
    }
    if cursor < text.len() {
        spans.push(Span::styled(text[cursor..].to_owned(), base_style));
    }
    Line::from(spans)
}

/// 绘制详情视图的标签栏、边框和当前面板内容；出错时显示错误文本，否则显示带搜索高亮的滚动正文。
fn draw_detail(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    let chunks = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).split(area);
    draw_detail_tabs(frame, chunks[0], app);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));
    let inner = block.inner(chunks[1]);
    frame.render_widget(block, chunks[1]);
    if let Some(error) = &app.detail_error {
        frame.render_widget(
            Paragraph::new(error.as_str())
                .style(Style::default().fg(Color::Red))
                .wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }
    app.prepare_detail_render(inner.width, inner.height);
    let (current_line, total_lines) = app.detail_line_position();
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));
    if total_lines > 0 {
        block = block.title_bottom(
            Line::from(Span::styled(
                format!(" {current_line}/{total_lines} "),
                Style::default().fg(Color::Gray),
            ))
            .right_aligned(),
        );
    }
    frame.render_widget(block, chunks[1]);
    let wrap_enabled = app.detail_wrap_enabled;
    let hscroll = app.detail_hscroll;
    let lines = app.visible_detail_lines();
    if wrap_enabled || hscroll == 0 {
        let buffer = frame.buffer_mut();
        for (row, line) in lines.iter().take(usize::from(inner.height)).enumerate() {
            let Ok(row) = u16::try_from(row) else {
                break;
            };
            buffer.set_line(inner.x, inner.y.saturating_add(row), line, inner.width);
        }
    } else {
        let lines = lines.to_vec();
        let paragraph =
            Paragraph::new(Text::from(lines)).scroll((0, hscroll.min(u16::MAX as usize) as u16));
        frame.render_widget(paragraph, inner);
    }
}

/// 绘制详情标签栏，并高亮当前面板。
fn draw_detail_tabs(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let mut spans = Vec::new();
    for pane in DetailPane::ALL {
        let active = pane == app.detail_pane;
        let disabled = pane == DetailPane::WebSocket && !app.detail_is_websocket;
        let title = pane.tab_label(disabled);
        let style = if active {
            Style::default()
                .bg(Color::Cyan)
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD)
        } else if disabled {
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::DIM)
        } else {
            Style::default().fg(Color::Gray)
        };
        spans.push(Span::styled(title, style));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// 根据终端尺寸将二维码与引导文本并排或上下排列；引导文本按宽度折行并支持滚动。
fn draw_guide(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    let scroll = app.guide_scroll;
    let qr_target = app.guide_qr_target;
    let Some(guide) = app.guide.as_ref() else {
        return;
    };
    let qr_lines = match qr_target {
        GuideQrTarget::Proxy => &guide.qr_proxy_lines,
        GuideQrTarget::Ca => &guide.qr_ca_lines,
    };
    let qr_width = qr_lines
        .iter()
        .map(|line| UnicodeWidthStr::width(line.as_str()))
        .max()
        .unwrap_or(0)
        .min(u16::MAX as usize) as u16;
    let qr_height = qr_lines.len().min(u16::MAX as usize) as u16;
    let qr_present = !qr_lines.is_empty() && qr_width > 0;
    let side_by_side =
        qr_present && area.width >= qr_width.saturating_add(24) && area.height >= qr_height;
    let stacked = qr_present
        && !side_by_side
        && area.width >= qr_width
        && area.height >= qr_height.saturating_add(8);
    let qr_fits = side_by_side || stacked;
    let text = guide_text(guide, qr_target, qr_present && !qr_fits);

    let text_area = if side_by_side {
        let panels =
            Layout::horizontal([Constraint::Min(20), Constraint::Length(qr_width)]).split(area);
        frame.render_widget(
            Paragraph::new(qr_lines.join("\n")),
            Rect {
                x: panels[1].x,
                y: panels[1].y,
                width: qr_width,
                height: qr_height.min(panels[1].height),
            },
        );
        panels[0]
    } else if stacked {
        let panels =
            Layout::vertical([Constraint::Min(4), Constraint::Length(qr_height)]).split(area);
        frame.render_widget(Paragraph::new(qr_lines.join("\n")), panels[1]);
        panels[0]
    } else {
        area
    };

    let wrapped = detail_style::wrap_styled_lines(&text, text_area.width);
    let viewport_height = usize::from(text_area.height);
    app.guide_page_size = viewport_height.max(1);
    let max_scroll = wrapped.lines.len().saturating_sub(viewport_height);
    let scroll = scroll.min(max_scroll);
    if app.guide_scroll != scroll {
        app.guide_scroll = scroll;
    }
    let end = scroll
        .saturating_add(viewport_height)
        .min(wrapped.lines.len());
    let visible = wrapped.lines[scroll..end].to_vec();
    frame.render_widget(Paragraph::new(Text::from(visible)), text_area);
}

/// 构建 IP 模式引导的行文本，包括地址、网卡列表、环境变量命令、指纹、CA 与 HTTP/3 链接、二维码目标、操作步骤与警告。
fn guide_text(
    guide: &GuideInfo,
    qr_target: GuideQrTarget,
    qr_does_not_fit: bool,
) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(Span::styled(
            "IP mode connection guide",
            Style::default().add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(format!("Proxy address: {}", guide.proxy_label)),
        Line::from(guide.proxy_usage.clone()),
    ];
    if !guide.addresses.is_empty() {
        lines.push(Line::from(
            "Local addresses (press a to switch the one shown in URLs and QR codes):",
        ));
        for (index, address) in guide.addresses.iter().enumerate() {
            let marker = if index == guide.selected_address {
                ">"
            } else {
                " "
            };
            let suffix = if index == guide.selected_address {
                " (selected)"
            } else {
                ""
            };
            lines.push(Line::from(format!(
                "  {marker} {} {}{suffix}",
                address.interface,
                crate::proxy::net::url_host(address.ip)
            )));
        }
    }
    if guide.proxy_url != guide.proxy_label {
        lines.push(Line::from(format!("Proxy URL: {}", guide.proxy_url)));
    }
    match &guide.proxy_env_command {
        Some(command) => {
            lines.push(Line::from("Proxy environment (press e to copy):"));
            for command_line in command.lines() {
                lines.push(Line::from(format!("  {command_line}")));
            }
        }
        None => lines.push(Line::from("Proxy environment: unavailable in reverse mode")),
    }
    if let Some(socks_label) = &guide.socks_label {
        lines.push(Line::from(format!("SOCKS5 proxy address: {socks_label}")));
        lines.push(Line::from(
            "  iOS Wi-Fi settings cannot configure SOCKS5; use an app-level setting if needed.",
        ));
    }
    if let Some(url) = &guide.ca_url {
        lines.push(Line::from(format!("CA download page: {url}")));
    } else {
        lines.push(Line::from("CA download page: unavailable"));
    }
    if guide.ca_fingerprint_sha256.is_empty() {
        lines.push(Line::from("CA SHA-256 fingerprint: unavailable"));
    } else {
        lines.push(Line::from(format!(
            "CA SHA-256 fingerprint: {}",
            guide.ca_fingerprint_sha256
        )));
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
    let (qr_label, qr_lines) = match qr_target {
        GuideQrTarget::Proxy => ("proxy URL", &guide.qr_proxy_lines),
        GuideQrTarget::Ca => ("CA download URL", &guide.qr_ca_lines),
    };
    if qr_lines.is_empty() {
        lines.push(Line::from(format!("QR code: {qr_label} unavailable")));
    } else {
        lines.push(Line::from(format!(
            "QR code: {qr_label} (press t to switch)"
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from("Steps:"));
    lines.push(Line::from(
        "  1. Put the client on the same network as this machine.",
    ));
    lines.push(Line::from(
        "  2. iPhone/iPad: Settings > Wi-Fi > (i) > Configure Proxy > Manual; enter the server and port above.",
    ));
    lines.push(Line::from(
        "     iOS Wi-Fi settings have no SOCKS5 option; configure SOCKS5 inside an app if needed.",
    ));
    lines.push(Line::from(
        "  3. Android: Wi-Fi > long-press network > Modify network > Advanced > Proxy > Manual.",
    ));
    lines.push(Line::from(
        "  4. Download the CA from the CA download page above and compare its SHA-256 fingerprint with this guide.",
    ));
    lines.push(Line::from(
        "  5. iPhone/iPad: install the profile, then Settings > General > About > Certificate Trust Settings > enable full trust for reqlog CA.",
    ));
    lines.push(Line::from(
        "     Android 7+: many apps trust only system CAs, so a user-installed CA may not be accepted.",
    ));
    lines.push(Line::from("  6. Press Enter to open the request list."));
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
fn draw_footer(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    let mut recent = app.messages.recent(2);
    let latest = recent.pop().unwrap_or_default();
    let older = recent.pop().unwrap_or_default();
    let width = usize::from(area.width);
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
            format!(
                "Filter: {}",
                edit_line_with_cursor(&app.filter_text, app.filter_cursor)
            ),
            Style::default()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
            "Enter keep | Esc clear | ←→ edit".to_owned(),
            latest,
        )
    } else if app.search.editing {
        let hint = if let Some(error) = &app.search.error {
            format!("Search error: {error}  | Enter apply | Esc clear")
        } else {
            format!(
                "Enter apply | Esc clear | ↑↓ history | Ctrl-T case:{} | Ctrl-R regex:{}",
                if app.search.case_sensitive {
                    "on"
                } else {
                    "off"
                },
                if app.search.regex { "on" } else { "off" }
            )
        };
        (
            format!(
                "Search{}: {}",
                app.search.flags_label(),
                edit_line_with_cursor(&app.search.text, app.search.cursor)
            ),
            Style::default()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
            hint,
            latest,
        )
    } else {
        let help = footer_help(app, width);
        (help, Style::default().fg(Color::Gray), older, latest)
    };
    let first = if UnicodeWidthStr::width(first.as_str()) <= width {
        first
    } else {
        truncate_display(&first, width)
    };
    let text = Text::from(vec![
        Line::from(Span::styled(first, first_style)),
        Line::from(Span::styled(second, Style::default().fg(Color::Yellow))),
        Line::from(Span::styled(third, Style::default().fg(Color::Yellow))),
    ]);
    frame.render_widget(Paragraph::new(text), area);
}

/// 在文本的字符光标位置插入块状光标符号，供输入状态显示。
fn edit_line_with_cursor(text: &str, cursor: usize) -> String {
    let mut output = String::with_capacity(text.len() + 4);
    let mut inserted = false;
    for (index, character) in text.chars().enumerate() {
        if index == cursor {
            output.push('█');
            inserted = true;
        }
        output.push(character);
    }
    if !inserted {
        output.push('█');
    }
    output
}

/// 根据终端宽度返回当前视图的快捷键提示，窄终端下改用精简文案避免关键操作被截断。
fn footer_help(app: &mut App, width: usize) -> String {
    match app.view {
        View::Guide => {
            if width >= 88 {
                "Enter continue  Esc back  ↑↓ scroll  a address  t switch QR  e copy env  q quit  r record  x clear  / filter"
                    .to_owned()
            } else if width >= 60 {
                "Enter continue  ↑↓ scroll  a address  t QR  e copy env  q quit  / filter"
                    .to_owned()
            } else {
                "Enter list  ↑↓ scroll  a address  t QR  q quit  / filter".to_owned()
            }
        }
        View::List => {
            if width >= 124 {
                "q quit r record x clear c clear-screen s search / filter o sort F follow R replay i stats Enter open y curl ? help ↑↓ PgUp/PgDn"
                    .to_owned()
            } else if width >= 88 {
                "q quit s search / filter o sort F follow R replay i stats Enter open y curl ? help"
                    .to_owned()
            } else {
                "q quit s search F follow R replay Enter open y curl".to_owned()
            }
        }
        View::Detail => {
            let search = app.search.text.trim().to_owned();
            if app.structured_tree_active() && search.is_empty() {
                if width >= 100 {
                    "Structured tree: ↑/↓ select  ←/→ fold/unfold  Enter/Space toggle  Tab pane  y curl  Esc back"
                        .to_owned()
                } else {
                    "Tree: ↑↓ select ←→ fold Enter toggle Tab pane".to_owned()
                }
            } else if app.detail_pane == DetailPane::WebSocket
                && app.detail_is_websocket
                && search.is_empty()
            {
                let selected = app
                    .ws_selected
                    .map_or_else(|| "none".to_owned(), |index| format!("#{}", index + 1));
                if width >= 96 {
                    format!(
                        "WebSocket frame {selected}  ↑/↓ select  d direction:{}  p copy payload  y curl  w wrap  Esc back",
                        app.ws_filter.label()
                    )
                } else {
                    format!("WS {selected} ↑↓ d:{} p copy", app.ws_filter.label())
                }
            } else if search.is_empty() {
                if width >= 116 {
                    "q quit Esc back Tab/←→ tab s search y curl R replay i stats w wrap H/L hscroll [ ] record ↑↓ PgUp/PgDn"
                        .to_owned()
                } else {
                    "q quit Esc back Tab s search y curl R replay w wrap [ ] ↑↓ PgUp/PgDn"
                        .to_owned()
                }
            } else if let Some(error) = &app.search.error {
                format!("Search error: {error}  s edit  Esc back")
            } else {
                let position = match app.detail_search_position() {
                    Some((current, total)) => format!("match {current}/{total}"),
                    None => "no match".to_owned(),
                };
                if width >= 72 {
                    format!(
                        "Search: {search}  {position}  n/N next  s edit  y curl  R replay  Esc back"
                    )
                } else {
                    format!("{search} {position} n/N s edit y R Esc")
                }
            }
        }
    }
}

fn draw_export_menu(frame: &mut Frame<'_>, area: Rect, selected: usize) {
    let item_count = ExportAction::ALL.len();
    let width = area.width.saturating_sub(4).clamp(1, 52);
    let height = (u16::try_from(item_count + 4).unwrap_or(u16::MAX))
        .min(area.height.saturating_sub(2).clamp(1, 14));
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let rect = Rect::new(x, y, width, height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(
            " Export / Copy ",
            Style::default()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let mut lines = Vec::with_capacity(item_count + 2);
    for (index, action) in ExportAction::ALL.iter().enumerate() {
        let marker = if index == selected { "> " } else { "  " };
        let style = if index == selected {
            Style::default()
                .bg(Color::Indexed(24))
                .fg(Color::White)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        lines.push(Line::from(Span::styled(
            format!("{marker}{}. {}", index + 1, action.label()),
            style,
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "↑/↓ choose  Enter run  1-6 run  Esc cancel",
        Style::default().fg(Color::DarkGray),
    )));
    frame.render_widget(Paragraph::new(Text::from(lines)), inner);
}

fn draw_stats(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    let width = area.width.saturating_sub(4).clamp(1, 88);
    let height = area.height.saturating_sub(2).clamp(1, 28);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let rect = Rect::new(x, y, width, height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(
            " Session & runtime statistics ",
            Style::default()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let resources = app.resource_snapshot();
    let host_width = usize::from(inner.width).saturating_sub(44).clamp(10, 38);
    let viewport = usize::from(inner.height);
    app.stats_page_size = viewport.max(1);
    let previous_scroll = app.stats_scroll;
    let (scroll, visible) = {
        let stats = app.cached_session_stats();
        let prefix = stats_prefix_lines(stats, &resources, host_width);
        let host_rows = stats.hosts.len().max(1);
        let host_start = prefix.len();
        let footer_start = host_start + host_rows;
        let total_lines = footer_start + 2;
        let max_scroll = total_lines.saturating_sub(viewport);
        let scroll = previous_scroll.min(max_scroll);
        let end = scroll.saturating_add(viewport).min(total_lines);
        let mut visible = Vec::with_capacity(end.saturating_sub(scroll));
        for index in scroll..end {
            let line = if let Some(line) = prefix.get(index) {
                line.clone()
            } else if index < footer_start {
                if let Some(host) = stats.hosts.get(index - host_start) {
                    stats_host_line(host, host_width)
                } else {
                    Line::from(Span::styled(
                        "  (no records)",
                        Style::default().fg(Color::DarkGray),
                    ))
                }
            } else if index == footer_start {
                Line::from("")
            } else {
                Line::from(Span::styled(
                    "↑/↓ PgUp/PgDn scroll   Esc/i close",
                    Style::default().fg(Color::DarkGray),
                ))
            };
            visible.push(line);
        }
        (scroll, visible)
    };
    app.stats_scroll = scroll;
    frame.render_widget(Paragraph::new(Text::from(visible)), inner);
}

fn stats_prefix_lines(
    stats: &super::stats::SessionStats,
    resources: &ResourceStats,
    host_width: usize,
) -> Vec<Line<'static>> {
    let label_style = Style::default()
        .fg(Color::LightBlue)
        .add_modifier(Modifier::BOLD);
    let metric = |label: &str, value: String| {
        Line::from(vec![
            Span::styled(format!("  {label}"), Style::default().fg(Color::Gray)),
            Span::raw(format!(": {value}")),
        ])
    };
    let header = format!(
        "  {:<host_width$}  {:>6}  {:>6}  {:>5}  {:>9}",
        "HOST", "COUNT", "ERRORS", "SLOW", "BYTES"
    );
    let mut lines = Vec::with_capacity(12);
    let runtime_heading = match resources.process_pid {
        Some(pid) => format!("Runtime (reqlog PID {pid})"),
        None => "Runtime".to_owned(),
    };
    lines.push(Line::from(Span::styled(runtime_heading, label_style)));
    if resources.available {
        let system_cpu = if resources.cpu_ready {
            format!(
                "{:.1}% ({} logical CPUs)",
                resources.system_cpu_percent, resources.cpu_count
            )
        } else {
            format!("sampling... ({} logical CPUs)", resources.cpu_count)
        };
        lines.push(metric("System CPU", system_cpu));
        let memory = match percent(
            resources.system_memory_used_bytes,
            resources.system_memory_total_bytes,
        ) {
            Some(used_percent) => format!(
                "{} / {} ({used_percent:.1}%)",
                format_size(resources.system_memory_used_bytes),
                format_size(resources.system_memory_total_bytes)
            ),
            None => "unavailable".to_owned(),
        };
        lines.push(metric("System memory", memory));
        if resources.process_pid.is_some() {
            let process_cpu = if !resources.cpu_ready {
                "sampling...".to_owned()
            } else if resources.cpu_count > 1 {
                format!(
                    "{:.1}% of all CPUs ({:.1}% of 1 core)",
                    resources.process_cpu_total_percent, resources.process_cpu_percent
                )
            } else {
                format!("{:.1}%", resources.process_cpu_percent)
            };
            lines.push(metric("Reqlog CPU", process_cpu));
            let process_memory = match percent(
                resources.process_memory_bytes,
                resources.system_memory_total_bytes,
            ) {
                Some(memory_percent) => format!(
                    "{} ({memory_percent:.1}% of RAM)",
                    format_size(resources.process_memory_bytes)
                ),
                None => format_size(resources.process_memory_bytes),
            };
            lines.push(metric("Reqlog memory (RSS)", process_memory));
        } else {
            lines.push(metric("Reqlog process", "unavailable".to_owned()));
        }
    } else {
        lines.push(Line::from(Span::styled(
            "  System metrics unavailable",
            Style::default().fg(Color::DarkGray),
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled("Records", label_style),
        Span::raw(format!(
            ": {}  (completed {}, pending {}, errors {})",
            stats.total, stats.completed, stats.pending, stats.errors
        )),
    ]));
    lines.push(Line::from(vec![
        Span::styled("Slow", label_style),
        Span::raw(format!(
            ": {} (>= {SLOW_REQUEST_MS}ms), very slow: {} (>= {VERY_SLOW_REQUEST_MS}ms)",
            stats.slow, stats.very_slow
        )),
    ]));
    lines.push(Line::from(vec![
        Span::styled("Traffic", label_style),
        Span::raw(format!(
            ": {} response bytes",
            format_size(stats.response_bytes)
        )),
    ]));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        format!("Hosts ({})", stats.hosts.len()),
        label_style,
    )));
    lines.push(Line::from(Span::styled(
        header,
        Style::default()
            .fg(Color::LightCyan)
            .add_modifier(Modifier::BOLD),
    )));
    lines
}

fn stats_host_line(host: &super::stats::HostStats, host_width: usize) -> Line<'static> {
    let name = truncate_display(&host.host, host_width);
    let padding = host_width.saturating_sub(UnicodeWidthStr::width(name.as_str()));
    Line::from(format!(
        "  {name}{}  {:>6}  {:>6}  {:>5}  {:>9}",
        " ".repeat(padding),
        host.count,
        host.errors,
        host.slow,
        format_size(host.response_bytes)
    ))
}

fn draw_help(frame: &mut Frame<'_>, area: Rect) {
    let width = area.width.saturating_sub(4).clamp(1, 78);
    let height = area.height.saturating_sub(2).clamp(1, 30);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    let rect = Rect::new(x, y, width, height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(
            " Help ",
            Style::default()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    frame.render_widget(
        Paragraph::new(Text::from(help_lines())).wrap(Wrap { trim: false }),
        inner,
    );
}

fn help_lines() -> Vec<Line<'static>> {
    let heading = |title: &str| {
        Span::styled(
            title.to_owned(),
            Style::default()
                .fg(Color::LightBlue)
                .add_modifier(Modifier::BOLD),
        )
    };
    vec![
        Line::from(Span::styled(
            "Keyboard shortcuts (press ?, Esc, or q to close)",
            Style::default()
                .fg(Color::LightCyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(vec![
            heading("Global"),
            Span::raw(
                "  q/Ctrl-C quit  r record  R replay  x clear  c clear-screen  s search  / filter  i stats  y copy curl  e export  g guide  ? help",
            ),
        ]),
        Line::from(vec![
            heading("Guide"),
            Span::raw(
                "  ↑/↓ j/k PgUp/PgDn Home/End scroll  a address  t QR  e copy env  r record  x clear  / filter  Enter/Esc back",
            ),
        ]),
        Line::from(vec![
            heading("List"),
            Span::raw(
                "  ↑/↓ j/k move  PgUp/PgDn page  Home/End first/last  f filter preset  o sort  F follow/freeze  Enter detail  Esc clear search",
            ),
        ]),
        Line::from(vec![
            heading("Detail"),
            Span::raw("  Tab/Shift-Tab ←/→ h/l pane  ↑/↓ j/k PgUp/PgDn Home/End scroll"),
        ]),
        Line::from(vec![
            heading("Detail"),
            Span::raw("  n/N match  w wrap  H/L h-scroll  [ ] prev/next record  Esc back"),
        ]),
        Line::from(vec![
            heading("Structured"),
            Span::raw("  ↑/↓ j/k node  ←/→ h/l fold  Enter/Space toggle  Tab pane"),
        ]),
        Line::from(vec![
            heading("WebSocket"),
            Span::raw("  ↑/↓ j/k frame  d direction  p copy payload"),
        ]),
        Line::from(vec![
            heading("Stats"),
            Span::raw("  ↑/↓ j/k PgUp/PgDn Home/End scroll  Esc/i/q close"),
        ]),
        Line::from(vec![
            heading("Export"),
            Span::raw("  ↑/↓ j/k choose  Enter/1-6 run  Esc/q cancel"),
        ]),
        Line::from(vec![
            heading("Clear"),
            Span::raw("  y confirm  n/Esc cancel  q quit"),
        ]),
        Line::from(vec![
            heading("Input"),
            Span::raw("  ←/→ Home/End  Bksp/Del  Ctrl-U/W  paste  Enter apply  Esc clear"),
        ]),
        Line::from(vec![
            heading("Search"),
            Span::raw("  ↑/↓ history  Ctrl-T case  Ctrl-R regex  Enter apply  Esc clear"),
        ]),
        Line::from(vec![
            heading("Filter"),
            Span::raw(
                "  method: status:(code/4xx/range) host: url: size: duration: state: content:(json/xml/doc/form/text/bin/ws/tun) header: body: word  !negate AND case-insensitive",
            ),
        ]),
    ]
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes}B");
    }
    const UNITS: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1}{}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::defs::AccessMode;
    use crate::defs::ProxyDirection;
    use crate::defs::listen::{CA_HTTP_PORT, HTTP_PORT, IP_LISTEN, SOCKS_PORT, SYSTEM_LISTEN};
    use crate::proxy::ProxyActivity;
    use crate::record::{
        ConnectionType, Direction, Record, RecordState, RequestData, ResponseData, Timing,
    };
    use crate::session::{LiveSession, RuntimeMessages};
    use crate::tui::app::{GuideAddress, GuideSource, KeyAction};
    use crate::tui::detail_style;
    use crate::tui::guide::render_ip_guide;

    fn loopback_listen_label() -> String {
        format!("127.0.0.1:{HTTP_PORT}")
    }

    fn lan_http_label() -> String {
        format!("192.168.1.5:{HTTP_PORT}")
    }

    fn lan_http_url() -> String {
        format!("http://192.168.1.5:{HTTP_PORT}")
    }

    fn lan_http_usage() -> String {
        format!("Set the client's HTTP proxy to 192.168.1.5:{HTTP_PORT}.")
    }

    fn lan_env_command() -> String {
        format!(
            "export HTTP_PROXY=http://192.168.1.5:{HTTP_PORT}\nexport HTTPS_PROXY=http://192.168.1.5:{HTTP_PORT}"
        )
    }

    fn lan_http3_url() -> String {
        format!("https://192.168.1.5:{HTTP_PORT}/")
    }

    fn lan_socks_label() -> String {
        format!("192.168.1.5:{SOCKS_PORT}")
    }

    fn lan_ca_url() -> String {
        format!("http://192.168.1.5:{CA_HTTP_PORT}/")
    }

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
            SYSTEM_LISTEN.to_string(),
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
        assert!(first_line.contains(&SYSTEM_LISTEN.to_string()));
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
        app.search.text = "example.com".to_owned();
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
        assert!(text.contains("WebSocket (n/a)"));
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
        let text = detail_style::styled_detail_text("hello World", "world");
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
        let fingerprint = "0123456789abcdef".repeat(4);
        let guide = GuideInfo {
            proxy_label: lan_http_label(),
            proxy_url: lan_http_url(),
            proxy_usage: lan_http_usage(),
            proxy_env_command: Some(lan_env_command()),
            socks_label: Some(lan_socks_label()),
            http3_url: Some(lan_http3_url()),
            ca_url: Some(lan_ca_url()),
            ca_fingerprint_sha256: fingerprint.clone(),
            qr_proxy_lines: vec!["@@".to_owned()],
            qr_ca_lines: vec!["##".to_owned()],
            warnings: vec!["The IP-mode proxy has no authentication.".to_owned()],
            ca_error: None,
            addresses: Vec::new(),
            selected_address: 0,
            source: None,
        };
        let mut app = App::new(
            AccessMode::Ip,
            IP_LISTEN.to_string(),
            session,
            RuntimeMessages::new(),
            Some(guide),
            None,
        );
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();

        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        let text = screen_text(&terminal);
        assert!(text.contains("IP mode connection guide"));
        assert!(text.contains(&lan_http_label()));
        assert!(text.contains(&format!("Proxy URL: {}", lan_http_url())));
        assert!(text.contains("Proxy environment (press e to copy):"));
        assert!(text.contains(&format!("export HTTP_PROXY={}", lan_http_url())));
        assert!(text.contains(&format!("export HTTPS_PROXY={}", lan_http_url())));
        assert!(text.contains(&format!("CA SHA-256 fingerprint: {fingerprint}")));
        assert!(text.contains("QR code: CA download URL"));
        assert!(text.contains("##"));
        assert!(text.contains(&format!("SOCKS5 proxy address: {}", lan_socks_label())));
        assert!(text.contains("iOS Wi-Fi settings cannot configure SOCKS5"));
        assert!(text.contains(&lan_ca_url()));
        assert!(text.contains(&format!("HTTP/3 (QUIC): {}", lan_http3_url())));
        assert!(text.contains("http:0 socks:0 ca:0"));
        assert!(!text.contains("Connectivity check:"));
        assert!(text.contains("Warning:"));

        let key = |character| {
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(character),
                crossterm::event::KeyModifiers::NONE,
            )
        };
        app.handle_key(key('t'));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let switched = screen_text(&terminal);
        assert!(switched.contains("QR code: proxy URL"));
        assert!(switched.contains("@@"));
        assert_eq!(app.guide_qr_target, GuideQrTarget::Proxy);

        match app.handle_key(key('e')) {
            KeyAction::CopyText { text, notice } => {
                assert_eq!(text, lan_env_command());
                assert!(notice.contains("proxy environment"));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn guide_lists_addresses_and_status_bar_shows_client_activity() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        let activity = ProxyActivity::default();
        activity.record_forward_request("192.168.1.23:51234".parse().unwrap());
        let guide = render_ip_guide(
            GuideSource {
                proxy_addr: IP_LISTEN,
                socks_addr: Some(crate::defs::listen::IP_SOCKS_LISTEN),
                direction: ProxyDirection::Forward,
                ca_addr: Some(crate::defs::listen::CA_HTTP_LISTEN),
                ca_error: None,
                http3_addr: None,
                ca_fingerprint_sha256: "00".repeat(32),
            },
            vec![
                GuideAddress {
                    interface: "en0".to_owned(),
                    ip: "192.168.1.5".parse().unwrap(),
                },
                GuideAddress {
                    interface: "en1".to_owned(),
                    ip: "10.0.0.8".parse().unwrap(),
                },
            ],
            0,
        );
        let mut app = App::new(
            AccessMode::Ip,
            IP_LISTEN.to_string(),
            session,
            RuntimeMessages::new(),
            Some(guide),
            None,
        )
        .with_activity(activity);
        let mut terminal = Terminal::new(TestBackend::new(140, 60)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = screen_text(&terminal);
        assert!(text.contains("Local addresses (press a to switch"));
        assert!(text.contains("> en0 192.168.1.5 (selected)"));
        assert!(text.contains("en1 10.0.0.8"));
        assert!(text.contains("client:192.168.1.23 http:1 socks:0 ca:0"));
        assert!(text.contains("QR code: CA download URL"));

        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('a'),
            crossterm::event::KeyModifiers::NONE,
        ));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = screen_text(&terminal);
        assert!(text.contains("> en1 10.0.0.8 (selected)"));
        assert!(text.contains("Proxy address: 10.0.0.8:28600"));
        assert!(text.contains("QR code: CA download URL"));

        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('t'),
            crossterm::event::KeyModifiers::NONE,
        ));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = screen_text(&terminal);
        assert_eq!(app.guide_qr_target, GuideQrTarget::Proxy);
        assert!(text.contains("QR code: proxy URL"));
    }

    #[test]
    fn status_bar_shows_ca_activity_and_keeps_qr_code() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        let activity = ProxyActivity::default();
        activity.record_ca_request("192.168.1.23:51234".parse().unwrap());
        let guide = render_ip_guide(
            GuideSource {
                proxy_addr: IP_LISTEN,
                socks_addr: Some(crate::defs::listen::IP_SOCKS_LISTEN),
                direction: ProxyDirection::Forward,
                ca_addr: Some(crate::defs::listen::CA_HTTP_LISTEN),
                ca_error: None,
                http3_addr: None,
                ca_fingerprint_sha256: "00".repeat(32),
            },
            vec![GuideAddress {
                interface: "en0".to_owned(),
                ip: "192.168.1.5".parse().unwrap(),
            }],
            0,
        );
        let mut app = App::new(
            AccessMode::Ip,
            IP_LISTEN.to_string(),
            session,
            RuntimeMessages::new(),
            Some(guide),
            None,
        )
        .with_activity(activity);
        let mut terminal = Terminal::new(TestBackend::new(140, 60)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = screen_text(&terminal);
        assert!(text.contains("client:192.168.1.23 http:0 socks:0 ca:1"));
        assert!(text.contains("QR code: CA download URL"));
    }

    #[test]
    fn visible_row_range_scrolls_selection_into_view() {
        let mut state = TableState::default();
        state.select(Some(0));
        assert_eq!(visible_row_range(100, &state, 10), (0, 10));

        state.select(Some(20));
        assert_eq!(visible_row_range(100, &state, 10), (11, 21));

        *state.offset_mut() = 5;
        state.select(Some(7));
        assert_eq!(visible_row_range(100, &state, 10), (5, 15));

        state.select(None);
        *state.offset_mut() = 3;
        assert_eq!(visible_row_range(100, &state, 0), (3, 3));
        assert_eq!(visible_row_range(0, &state, 10), (0, 0));
    }

    #[test]
    fn list_renders_only_the_visible_window_and_keeps_selection_in_view() {
        let session = Arc::new(LiveSession::new(
            1000,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        for index in 0..100 {
            session
                .start_record(record(
                    &format!("r{index}"),
                    "GET",
                    &format!("http://example.com/{index}"),
                ))
                .unwrap();
        }
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        );
        app.refresh();
        app.table_state.select(Some(50));
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();

        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        assert_eq!(app.table_state.offset(), 46);
        let text = screen_text(&terminal);
        assert!(text.contains("example.com/49"));
        assert!(!text.contains("example.com/0"));
    }

    #[test]
    fn narrow_terminal_hides_optional_list_columns() {
        let mut app = app_with_record();
        app.refresh();
        let mut wide_terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        wide_terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let wide = screen_text(&wide_terminal);
        for header in [
            "METHOD", "TARGET", "STATUS", "TYPE", "STATE", "CONNECT", "DURATION", "SIZE",
        ] {
            assert!(wide.contains(header), "missing {header} at width 100");
        }

        let mut narrow_terminal = Terminal::new(TestBackend::new(40, 20)).unwrap();
        narrow_terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let narrow = screen_text(&narrow_terminal);
        assert!(narrow.contains("METHOD"));
        assert!(narrow.contains("TARGET"));
        assert!(narrow.contains("STATUS"));
        assert!(narrow.contains("TYPE"));
        assert!(!narrow.contains("CONNECT"));
        assert!(!narrow.contains("STATE"));
        assert!(!narrow.contains("DURATION"));
        assert!(!narrow.contains("SIZE"));
    }

    #[test]
    fn list_type_column_shows_content_kind() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        let mut json = record("json", "GET", "http://example.com/api");
        json.state = RecordState::Completed;
        json.response = Some(ResponseData {
            status_code: 200,
            headers: vec![crate::record::Header {
                name: "Content-Type".to_owned(),
                value: "application/json".to_owned(),
            }],
            body: None,
        });
        let mut websocket = record("ws", "GET", "http://example.com/socket");
        websocket.connection_type = ConnectionType::WebSocket;
        websocket.state = RecordState::Completed;
        session.start_record(json).unwrap();
        session.start_record(websocket).unwrap();
        let mut app = App::new(
            AccessMode::System,
            SYSTEM_LISTEN.to_string(),
            session,
            RuntimeMessages::new(),
            None,
            Some("reqlog".to_owned()),
        );
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        let text = screen_text(&terminal);
        assert!(text.contains("TYPE"));
        assert!(text.contains("JSON"));
        assert!(text.contains("WS"));
    }

    #[test]
    fn edit_line_places_cursor_at_character_position() {
        assert_eq!(edit_line_with_cursor("abcd", 2), "ab█cd");
        assert_eq!(edit_line_with_cursor("中文", 1), "中█文");
        assert_eq!(edit_line_with_cursor("", 0), "█");
        assert_eq!(edit_line_with_cursor("ab", 9), "ab█");
    }

    #[test]
    fn guide_scrolls_when_content_exceeds_the_terminal_height() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            false,
            None,
            RuntimeMessages::new(),
        ));
        let guide = GuideInfo {
            proxy_label: lan_http_label(),
            proxy_url: lan_http_url(),
            proxy_usage: lan_http_usage(),
            proxy_env_command: None,
            socks_label: None,
            http3_url: None,
            ca_url: Some(lan_ca_url()),
            ca_fingerprint_sha256: String::new(),
            qr_proxy_lines: Vec::new(),
            qr_ca_lines: Vec::new(),
            warnings: (0..20)
                .map(|index| format!("warning line {index}"))
                .chain(std::iter::once("tail-marker".to_owned()))
                .collect(),
            ca_error: None,
            addresses: Vec::new(),
            selected_address: 0,
            source: None,
        };
        let mut app = App::new(
            AccessMode::Ip,
            IP_LISTEN.to_string(),
            session,
            RuntimeMessages::new(),
            Some(guide),
            None,
        );
        let mut terminal = Terminal::new(TestBackend::new(40, 8)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let top = screen_text(&terminal);
        assert!(top.contains("IP mode connection guide"));
        assert!(!top.contains("tail-marker"));

        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        app.handle_key(key(KeyCode::Down));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let scrolled = screen_text(&terminal);
        assert_ne!(scrolled, top);

        app.handle_key(key(KeyCode::End));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let bottom = screen_text(&terminal);
        assert!(bottom.contains("tail-marker"));

        app.handle_key(key(KeyCode::Down));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert_eq!(screen_text(&terminal), bottom);
    }

    #[test]
    fn narrow_status_bar_truncates_prefix_instead_of_hiding_fixed_fields() {
        let mut app = app_with_record();
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = screen_text(&terminal);
        let first_line = text.lines().next().unwrap();
        assert!(first_line.contains("mode:system"));
        assert!(first_line.contains("recording"));
        assert!(first_line.contains("sysproxy:reqlog"));
    }

    #[test]
    fn detail_search_footer_reports_no_match() {
        let mut app = app_with_record();
        app.refresh();
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Enter,
            crossterm::event::KeyModifiers::NONE,
        ));
        app.search.text = "zzz-not-present".to_owned();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen_text(&terminal).contains("no match"));
    }

    #[test]
    fn help_overlay_is_rendered_and_preserves_underlying_view() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut app = app_with_record();
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(!screen_text(&terminal).contains("Keyboard shortcuts"));

        app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = screen_text(&terminal);
        assert!(text.contains("Keyboard shortcuts"));
        assert!(text.contains("Detail"));
        assert!(text.contains("R replay"));
        assert!(text.contains("Stats"));
        assert!(text.contains("Esc/i/q close"));
        assert!(text.contains("Export"));
        assert!(text.contains("Clear"));
        assert!(text.contains("Enter apply"));

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(!screen_text(&terminal).contains("Keyboard shortcuts"));
    }

    #[test]
    fn list_search_highlights_matching_fragments() {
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
            .start_record(record("second", "GET", "http://example.com/beta"))
            .unwrap();
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        );
        app.search.text = "example".to_owned();
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        let text = screen_text(&terminal);
        let buffer = terminal.backend().buffer();
        let rows = text
            .lines()
            .enumerate()
            .filter_map(|(row, line)| line.find("example.com").map(|column| (row, column)))
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 2);
        let (selected_row, selected_column) = rows[0];
        let selected_cell = buffer
            .cell((selected_column as u16, selected_row as u16))
            .unwrap();
        assert!(
            selected_cell
                .style()
                .add_modifier
                .contains(Modifier::UNDERLINED)
        );
        let (row, column) = rows[1];
        let cell = buffer.cell((column as u16, row as u16)).unwrap();
        assert_eq!(cell.style().bg, Some(Color::Yellow));
        assert_eq!(cell.style().fg, Some(Color::Black));
    }

    #[test]
    fn detail_shows_line_position_indicator() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut app = app_with_record();
        app.refresh();
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let (current, total) = app.detail_line_position();
        assert_eq!(current, 1);
        assert!(total > 1);
        assert!(screen_text(&terminal).contains(&format!(" {current}/{total} ")));

        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let (moved, total_after) = app.detail_line_position();
        assert!(moved > 1);
        assert_eq!(total_after, total);
        assert!(screen_text(&terminal).contains(&format!(" {moved}/{total_after} ")));
    }

    #[test]
    fn stats_overlay_shows_totals_and_host_breakdown() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let mut app = app_with_record();
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = screen_text(&terminal);
        assert!(text.contains("Session & runtime statistics"));
        assert!(text.contains("Runtime (reqlog PID"));
        assert!(text.contains("System CPU:"));
        assert!(text.contains("System memory:"));
        assert!(text.contains("Reqlog CPU:"));
        assert!(text.contains("Reqlog memory (RSS):"));
        assert!(text.contains("Records: 1"));
        assert!(text.contains("Hosts (1)"));
        assert!(text.contains("example.com"));

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(!screen_text(&terminal).contains("Session & runtime statistics"));
    }

    #[test]
    fn size_format_uses_large_units() {
        assert_eq!(format_size(1023), "1023B");
        assert_eq!(format_size(1024), "1.0KiB");
        assert_eq!(format_size(16 * 1024 * 1024 * 1024), "16.0GiB");
    }

    #[test]
    fn stats_overlay_virtualizes_and_scrolls_host_rows() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let session = Arc::new(LiveSession::new(
            100,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        for index in 0..40 {
            session
                .start_record(record(
                    &format!("r{index}"),
                    "GET",
                    &format!("http://host-{index:02}.example/"),
                ))
                .unwrap();
        }
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        );
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = screen_text(&terminal);
        assert!(text.contains("host-00.example"));
        assert!(!text.contains("host-39.example"));
        assert_eq!(app.stats_page_size, 20);

        app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = screen_text(&terminal);
        assert!(text.contains("host-39.example"));
        assert!(text.contains("Esc/i close"));
        assert!(!text.contains("host-00.example"));
    }

    #[test]
    fn list_title_shows_filtered_and_total_counts() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        session
            .start_record(record("r1", "GET", "http://example.com/a"))
            .unwrap();
        session
            .start_record(record("r2", "POST", "http://example.com/b"))
            .unwrap();
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        );
        app.filter_text = "method:POST".to_owned();
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();

        terminal.draw(|frame| draw(frame, &mut app)).unwrap();

        assert!(screen_text(&terminal).contains("Requests 1/1 (1/2)"));
        assert!(screen_text(&terminal).contains("follow"));
    }

    #[test]
    fn list_title_shows_active_duration_sort() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        session
            .start_record(record("r1", "GET", "http://example.com/a"))
            .unwrap();
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        );
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();

        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen_text(&terminal).contains("Requests 1/1"));
        assert!(screen_text(&terminal).contains("follow"));
        assert!(!screen_text(&terminal).contains("duration"));

        let key = |character| {
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(character),
                crossterm::event::KeyModifiers::NONE,
            )
        };
        app.handle_key(key('o'));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen_text(&terminal).contains("duration ↓"));
        assert!(screen_text(&terminal).contains("frozen"));

        app.handle_key(key('o'));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert!(screen_text(&terminal).contains("duration ↑"));
        assert!(screen_text(&terminal).contains("frozen"));

        for label in ["status ↓", "size ↓", "size ↑"] {
            app.handle_key(key('o'));
            terminal.draw(|frame| draw(frame, &mut app)).unwrap();
            let text = screen_text(&terminal);
            assert!(text.contains(label), "missing sort label {label}");
            assert!(text.contains("frozen"));
        }

        app.handle_key(key('o'));
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let text = screen_text(&terminal);
        assert!(text.contains("follow"));
        assert!(!text.contains("status ↓"));
        assert!(!text.contains("size ↓"));
    }

    #[test]
    fn pending_rows_keep_a_stable_duration_placeholder_and_slow_styles() {
        let session = Arc::new(LiveSession::new(
            10,
            u64::MAX,
            true,
            None,
            RuntimeMessages::new(),
        ));
        session
            .start_record(record("r1", "GET", "http://example.com/a"))
            .unwrap();
        let mut app = App::new(
            AccessMode::Ip,
            loopback_listen_label(),
            session,
            RuntimeMessages::new(),
            None,
            None,
        );
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let first = screen_text(&terminal);
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        assert_eq!(screen_text(&terminal), first);
        assert!(!first.contains("ms"));

        assert_eq!(duration_style(2_000).fg, Some(Color::LightRed));
        assert_eq!(duration_style(1_999).fg, Some(Color::LightYellow));
        assert_eq!(duration_style(600).fg, Some(Color::LightYellow));
        assert_eq!(duration_style(100).fg, Some(Color::Gray));
    }
}
