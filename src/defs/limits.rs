use std::time::Duration;

/// 每个请求或响应最多捕获的正文字节数。
pub const BODY_BYTES: u64 = 5 * 1024 * 1024;
/// 每种模式最多保留的记录数。
pub const RECORDS: u64 = 5_000;
/// 全局捕获正文内存预算。
pub const MEMORY_BYTES: u64 = 256 * 1024 * 1024;
/// 终端显示保留的最大解压字节数。
pub const MAX_DECOMPRESSED_BYTES: usize = 32 * 1024 * 1024;
/// 二进制正文预览中显示的最大字节数。
pub const BINARY_PREVIEW_BYTES: usize = 4096;
/// 每个集合显示的最大结构化字段数。
pub const MAX_STRUCTURED_FIELDS: usize = 300;
/// 为显示而解析的最大 multipart 分段数。
pub const MAX_MULTIPART_PARTS: usize = 100;
/// JSON 树中渲染的最大节点数。
pub const MAX_JSON_TREE_NODES: usize = 2000;
/// JSON 树中渲染的最大嵌套深度。
pub const MAX_JSON_TREE_DEPTH: usize = 64;
/// 为结构化显示而格式化的最大标记字节数。
pub const MAX_MARKUP_PRETTY_BYTES: usize = 512 * 1024;
/// 单个 WebSocket 会话最多保留的消息条数。
pub const MAX_WEBSOCKET_MESSAGES: usize = 1_000;
/// 请求耗时达到该阈值（毫秒）时在列表中高亮提示。
pub const SLOW_REQUEST_MS: u64 = 500;
/// 请求耗时达到该阈值（毫秒）时在列表中红色加粗提示。
pub const VERY_SLOW_REQUEST_MS: u64 = 2_000;
/// 正文实时捕获的增量发布字节阈值。
pub const BODY_PUBLISH_BYTES: usize = 64 * 1024;
/// 正文实时捕获的增量发布时间间隔。
pub const BODY_PUBLISH_INTERVAL: Duration = Duration::from_millis(100);
/// 正文实时发布间隔随捕获正文增长的分段字节数。
pub const BODY_PUBLISH_INTERVAL_SCALE_BYTES: usize = 512 * 1024;
/// 通过 HTTP 上游代理建立 CONNECT 隧道时读取响应头的最大字节数。
pub const MAX_UPSTREAM_CONNECT_HEAD_BYTES: usize = 16 * 1024;
/// 直通隧道与 SOCKS5 桥接双向复制使用的缓冲区大小。
pub const TUNNEL_BUFFER_BYTES: usize = 64 * 1024;
/// TUI 列表搜索文本缓存的最大字节数。
pub const SEARCH_TEXT_CACHE_BYTES: usize = 32 * 1024 * 1024;
/// TUI 过滤条件匹配缓存的条目上限。
pub const FILTER_MATCH_CACHE_LIMIT: usize = 8_192;
/// TUI 详情面板文本缓存的最大字节数。
pub const DETAIL_PANE_CACHE_BYTES: usize = 16 * 1024 * 1024;
/// curl 命令中可直接内嵌正文的最大字节数。
pub const CURL_INLINE_BODY_BYTES: usize = 32 * 1024;
/// 系统与当前进程资源信息的采样刷新间隔。
pub const RESOURCE_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
