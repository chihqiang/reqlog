# reqlog

`reqlog` 是一个终端里的 HTTP/HTTPS 调试抓包工具：启动后同时运行代理和 TUI，请求实时可见。

## 安装

macOS 可以直接使用 [install.sh](install.sh) 安装最新版本：

```sh
curl -fsSL https://raw.githubusercontent.com/chihqiang/reqlog/main/install.sh | bash
```

默认安装到 `/usr/local/bin`，目录不可写时会使用 `sudo`。脚本会下载对应架构的 release，并校验 `checksums.txt`。

固定版本或安装到其他目录：

```sh
curl -fsSL https://raw.githubusercontent.com/chihqiang/reqlog/main/install.sh | REQLOG_VERSION=v0.0.1 bash
curl -fsSL https://raw.githubusercontent.com/chihqiang/reqlog/main/install.sh | REQLOG_INSTALL_DIR="$HOME/.local/bin" bash
```

安装完成后：

```sh
reqlog init
reqlog tui --mode system
```

安装脚本仅支持 macOS；其他平台请从源码构建。

## 主要能力

- **正向代理**：支持 HTTP 转发，以及 HTTPS MITM 解密。
- **WebSocket / WSS**：记录握手，并展示双向文本、二进制和控制消息；WSS 复用 HTTPS MITM 链路。
- **上游代理**：可通过 `--upstream` 将通向目标服务器的 HTTP/HTTPS 和 WebSocket 出站连接交给另一个 HTTP 或 SOCKS5 代理。
- **内置常量**：端口、方向、限额等使用代码中的固定常量。
- **两种接入模式**：`system` 与 `ip` 使用各自的监听端口；会话文件头记录模式，记录不会混用，不能在同一进程内切换。
- **TUI 详情**：Overview / Request / Response / Structured / WebSocket 五个标签页，支持全文搜索、JSON 美化与 JSON 树、XML/HTML 美化、表单/cookie/multipart 解析；`system` 模式录制默认暂停，`ip` 模式启动后自动开始录制。
- **会话保存**：`reqlog tui --save-session` 每次启动创建一个新的 `<session-id>.jsonl`；默认不创建会话文件，旧会话文件保留，不恢复旧记录。
- **完整重置**：`reqlog reset` 删除整个 `~/.reqlog`（CA、状态和旧会话），并尝试把当前 CA 从系统信任库移除。
- **CA 自动管理**：`reqlog init` 生成 CA 并安装到系统信任；TUI 启动时如果缺少 CA 会自动生成，私钥权限为 `0600`。
- **IP 模式接入引导**：显示代理地址、CA 下载 URL、终端二维码和安全提示；CA 下载 HTTP 服务仅在 IP 模式启动。
- **系统代理**：macOS 的 `system` 模式会临时接管手动 HTTP/HTTPS/SOCKS 系统代理，退出、Ctrl-C 或 SIGTERM 时恢复；设置前会保存恢复状态。
- **SOCKS5 接入**：`system` 模式和 `ip` 正向模式都会启动 SOCKS5 监听器，仅支持 TCP CONNECT；80/443/8080/8443 端口的连接桥接到 HTTP 代理并复用 HTTPS MITM/WebSocket 捕获，其余端口直接透明转发。

## 快速开始

```sh
cargo build --release

# 创建 ~/.reqlog、生成自签 CA，并安装为系统信任（需要系统授权）
./target/release/reqlog init

# 系统模式：管理 macOS 手动 HTTP/HTTPS/SOCKS 系统代理
./target/release/reqlog tui --mode system

# IP 模式：先显示接入引导，由其他设备或 app 把 HTTP 代理指向本机
./target/release/reqlog tui --mode ip

# 删除全部 reqlog 数据，并移除当前 CA 的系统信任
./target/release/reqlog reset
```

CA 也可以手动导入客户端。下载证书不等于信任：必须把 CA 安装到系统信任库、浏览器信任库或 app 自己的信任库，并显式信任。使用自带证书库或证书固定的 app 可能需要单独配置，部分 app 在固定证书时无法抓包。

**iPhone / iPad 特别注意**：在 Safari 里打开 CA 下载页并安装描述文件后，还必须进入 **“设置 → 通用 → 关于本机 → 证书信任设置”**，打开 `reqlog CA` 的**完全信任**开关。仅安装证书不等于信任；不打开这个开关，HTTPS 请求会被系统拒绝。这是 iOS/iPadOS 专属设置，Android 没有这个菜单。

## 命令

| 命令 | 作用 |
| --- | --- |
| `reqlog init [--renew-ca]` | 创建目录、生成 CA 并安装为系统信任；`--renew-ca` 显式重建后再安装。 |
| `reqlog tui [--mode system\|ip] [--save-session] [--upstream <URL>]` | 启动代理并进入 TUI，默认 `system`；传入 `--save-session` 时保存本次会话；传入 `--upstream` 时串接上游代理。 |
| `reqlog reset` | 移除当前 CA 的系统信任，并递归删除 `~/.reqlog`。 |

系统模式仅支持 macOS；其他平台请使用 `--mode ip`。

## 模式与隔离

- `system` 模式监听 `system_listen`（HTTP/HTTPS）和 `system_socks_listen`（SOCKS5），用于 macOS 的系统代理接入；不启动 CA 下载服务。
- `ip` 模式正向监听 `ip_listen`（HTTP/HTTPS）和 `ip_socks_listen`（SOCKS5），启动 CA 下载服务；适合只抓某个 app 或跨设备。IP 模式是显式 HTTP/SOCKS5 代理，不是 VPN/透明代理；不遵守代理设置、固定证书或使用 HTTP/3/QUIC 的 app 可能无法抓取（见 [FAQ](docs/faq.md)）。
- 默认不保存会话；传入 `--save-session` 时，每次 TUI 启动创建一个新的 `<session-id>.jsonl`，旧会话文件保留。
- 未选中的模式不会监听对应端口。

## IP 模式接入引导

`reqlog tui --mode ip` 启动后先显示接入引导，按 `Enter` 进入请求列表。引导会显示：

- 可用的本机地址、HTTP 代理端口和 SOCKS5 代理端口；
- HTTP/SOCKS5 代理设置方法；
- CA 下载页面 URL 和终端二维码；
- 同一局域网、安装/信任 CA 等步骤；
- 无认证代理的安全提示。

如果只绑定回环地址、没有可用局域网地址、二维码放不下，或 CA 下载服务端口被占用，引导会保留 URL 并给出警告或错误；按 `Enter` 仍可进入请求列表。CA 下载服务会继续运行到 TUI 退出。

## TUI 操作

- `q` / `Ctrl-C`：退出并恢复终端（系统模式下同时恢复系统代理）。
- `Enter`（引导页）：进入请求列表。
- 启动时底部显示本次的 `New session: <session-id>`；传入 `--save-session` 时对应 `sessions/<session-id>.jsonl`，否则没有会话文件；上次运行的记录不会加载。
- `r`：开始/暂停录制。`ip` 模式启动后自动开始录制，`system` 模式启动时暂停。
- 请求列表最新在前：停在第一条时会持续跟随，新请求仍出现在第一行；已向下查看历史记录时，选中的记录和滚动位置保持，不会被强行拉回最新。
- `x`：清空当前请求列表；需要再次确认，清空不会停止转发，也不会改变录制状态。
- `c`：只清空当前屏幕上的请求列表，不需要确认；不会停止转发或改变录制状态。
- `/`：编辑过滤条件。过滤只影响显示，不修改会话。
- 列表中 `↑`/`↓`、`j`/`k`、`PgUp`/`PgDn` 选择/翻页，`Enter` 打开详情。
- 详情中 `←`/`→`、`h`/`l`、`Tab`/`Shift-Tab` 切换标签页，`↑`/`↓` 或 `PgUp`/`PgDn` 滚动，`Esc` 返回列表。
- `s`：搜索。列表中搜索请求的 URL、方法、状态、headers、body 和 WebSocket 消息；详情中在当前标签页内高亮匹配并可用 `n`/`N` 跳到下一个/上一个匹配。`Enter` 应用，搜索输入时 `Esc` 清除。

过滤支持 `method:<METHOD>`、`status:<CODE>`、`status:4xx`、`host:<HOST>`、`url:<TEXT>` 和裸词（等价于 `url:`）；多个条件为 AND，不区分大小写。

## 详情与结构化查看

详情页有五个标签页：

- `Overview`：请求摘要、时间线、连接信息、错误。
- `Request`：请求行、请求头、请求 body；JSON 和 XML/HTML body 会美化显示。
- `Response`：响应状态、响应头、响应 body；JSON 和 XML/HTML body 会美化显示。
- `Structured`：解析后的结构化内容，包括 URL query 参数、请求/响应 cookies、表单字段、multipart parts、JSON 树，以及 XML/HTML 美化结果。
- `WebSocket`：WebSocket/WSS 握手记录和双向消息，包括消息方向、类型、相对耗时、负载和 Close 状态码。

JSON 美化使用标准缩进；JSON 树会展开嵌套的 object/array 并标注类型和节点数量。表单支持 `application/x-www-form-urlencoded` 和 `multipart/form-data`；cookies 会解析 `Cookie` 与 `Set-Cookie` 的属性。解析失败时会显示错误说明，不会隐藏原始 body。

详情正文使用语义配色：标题、字段名、headers、JSON 键/字符串/数字/布尔值、JSON 树节点、XML/HTML 标签和搜索匹配分别着色，便于快速扫读。

## 上游代理

默认情况下 reqlog 直连目标服务器。需要用现有代理访问网络时，可以用 `--upstream` 显式指定 HTTP 或 SOCKS5 上游代理：

```sh
./target/release/reqlog tui --mode system --upstream http://127.0.0.1:7897
./target/release/reqlog tui --mode ip --upstream socks5://127.0.0.1:7897
```

支持 `http://`、`socks5://` 和 `socks5h://`。代理认证、HTTPS 上游代理以及带路径、查询或片段的上游 URL 暂不支持。该设置作用于 `system` 和 `ip` 正向模式中的 HTTP/HTTPS 与 WebSocket 出站连接；`system` 模式仍会把系统代理临时指向 reqlog，再把 reqlog 的出站连接交给上游代理。

## 内置行为

当前构建固定使用正向代理和 HTTPS 全部解密。反向代理、HTTP/3 反向入口、Host 保留和上游 TLS 校验开关等只作为内部代码路径存在，不提供运行时配置或命令行入口；端口和捕获限额使用固定常量。自动保存通过 `reqlog tui --save-session` 开启。HTTP/3 正向捕获不在普通 HTTP 代理的能力范围内（QUIC 使用 UDP，需要 VPN/透明代理）。

## 固定常量与数据

- 数据根目录固定为 `~/.reqlog`；`reqlog init` 创建 `state/` 和 CA。
- 固定常量：系统监听 `127.0.0.1:28600`、系统 SOCKS5 监听 `127.0.0.1:28601`、IP 监听 `0.0.0.0:28602`、IP SOCKS5 监听 `0.0.0.0:28603`、CA 下载服务 `0.0.0.0:28604`、正向代理、HTTPS 全部尝试解密、body 上限 5 MiB、记录上限 5000、内存预算 256 MiB、会话保存默认关闭。
- 默认不创建 `sessions/` 目录或会话文件；传入 `--save-session` 后，每次 TUI 启动创建新的 `<session-id>.jsonl`，旧会话文件保留。
- 所有私有文件（CA 私钥和可能存在的旧会话文件）权限限制为 `0600`，数据目录为 `0700`。

## 常见问题（FAQ）

常见问题已拆分到 [docs/faq.md](docs/faq.md)，macOS 专属问题见 [docs/macos-faq.md](docs/macos-faq.md)。

## 平台说明

- 系统代理管理目前仅支持 macOS；Linux/其他平台请使用 `--mode ip`。
- CA 信任安装支持 macOS 系统信任库和常见 Linux 信任库；具体失败时会打印手工恢复步骤。
- 仅键盘操作，不支持复制或会话管理。

## 开发与测试

代码禁止 `unsafe`；Rust 文档注释使用中文，标识符、错误信息和测试断言消息保持英文。

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
```

代理集成测试位于 `tests/`，覆盖 HTTP 转发、HTTPS MITM、CONNECT 直通、反向代理、HTTP/3 反向入口、WebSocket/WSS、SOCKS5 桥接和 CA 下载服务。
