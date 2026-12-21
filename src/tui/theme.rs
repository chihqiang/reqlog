use ratatui::style::{Color, Modifier, Style};

use crate::config::limits::{SLOW_REQUEST_MS, VERY_SLOW_REQUEST_MS};
use crate::record::RecordState;

/// HTTP 方法对应的列表与详情行样式。
pub(crate) fn method_style(method: &str) -> Style {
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

/// HTTP 状态码对应的列表与详情值样式。
pub(crate) fn status_style(status: u16) -> Style {
    let color = match status {
        200..=299 => Color::LightGreen,
        300..=399 => Color::LightYellow,
        400..=499 => Color::LightRed,
        500..=599 => Color::Red,
        _ => Color::Gray,
    };
    Style::default().fg(color)
}

/// 记录生命周期状态对应的样式。
pub(crate) fn state_style(state: RecordState) -> Style {
    Style::default().fg(match state {
        RecordState::Completed => Color::LightGreen,
        RecordState::Pending => Color::Yellow,
        RecordState::Error => Color::LightRed,
    })
}

/// 按慢请求阈值区分耗时的列表样式。
pub(crate) fn duration_style(duration_ms: u64) -> Style {
    if duration_ms >= VERY_SLOW_REQUEST_MS {
        Style::default()
            .fg(Color::LightRed)
            .add_modifier(Modifier::BOLD)
    } else if duration_ms >= SLOW_REQUEST_MS {
        Style::default().fg(Color::LightYellow)
    } else {
        Style::default().fg(Color::Gray)
    }
}

/// 暗色占位与次要信息样式。
pub(crate) fn dim_style() -> Style {
    Style::default().fg(Color::DarkGray)
}

/// 详情正文中的搜索高亮样式。
pub(crate) fn search_style() -> Style {
    Style::default()
        .fg(Color::Black)
        .bg(Color::Yellow)
        .add_modifier(Modifier::BOLD)
}

/// 列表单元格中的搜索高亮样式；附加下划线以在选中行高亮背景上仍可辨识。
pub(crate) fn list_search_style() -> Style {
    search_style().add_modifier(Modifier::UNDERLINED)
}
