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
