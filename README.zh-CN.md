# 🚀 reqlog

🌐 [English](README.md) | **简体中文**

[![CI](https://github.com/chihqiang/reqlog/actions/workflows/check.yml/badge.svg?branch=main)](https://github.com/chihqiang/reqlog/actions/workflows/check.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.100%2B-orange.svg)](https://www.rust-lang.org/)

`reqlog` 是一个终端里的 HTTP/HTTPS 调试抓包工具：启动后同时运行代理和 TUI，请求实时可见。

## 📦 安装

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

## ✨ 主要能力

- 🌐 **正向代理**：支持 HTTP 转发，以及 HTTPS MITM 解密。
- 🔌 **WebSocket / WSS**：记录握手，并展示双向文本、二进制和控制消息；WSS 复用 HTTPS MITM 链路。
- 🔗 **上游代理**：可通过 `--upstream` 将通向目标服务器的 HTTP/HTTPS 和 WebSocket 出站连接交给另一个 HTTP 或 SOCKS5 代理。
- 🔁 **请求重放**：在列表或详情中按 `R` 直接通过当前代理出站路由（含 `--upstream` 上游或反向代理上游）重放选中请求，并生成新的待处理/完成/错误记录以便对比响应。
- 📐 **内置常量**：端口、方向、限额等使用代码中的固定常量。
- 🧩 **两种接入模式**：`system` 与 `ip` 使用各自的监听端口；会话文件头记录模式，记录不会混用，不能在同一进程内切换。
- 🖥️ **TUI 详情**：Overview / Request / Response / Structured / WebSocket 五个标签页，支持全文搜索、JSON 美化与 JSON 树、XML/HTML 美化、表单/cookie/multipart 解析；`system` 模式录制默认暂停，`ip` 模式启动后自动开始录制。
- 📊 **会话与运行统计**：在 TUI 中按 `i` 打开/关闭统计浮层，查看系统 CPU/内存、reqlog 进程 PID/CPU/RSS 内存，以及会话总数、状态分布、慢请求、响应流量和按 host 聚合的明细；资源信息约每秒刷新。
- 💾 **会话保存**：`reqlog tui --save-session` 每次启动创建一个新的 `<session-id>.jsonl`；默认不创建会话文件，旧会话文件保留，不恢复旧记录。
- 🧹 **完整重置**：`reqlog reset` 删除整个 `~/.reqlog`（CA、状态和旧会话），并尝试把当前 CA 从系统信任库移除。
- 🔐 **CA 自动管理**：`reqlog init` 生成 CA 并安装到系统信任；TUI 启动时如果缺少 CA 会自动生成，私钥权限为 `0600`。
- 📡 **IP 模式接入引导**：显示代理地址与可复制的代理环境变量命令、CA 下载 URL 与 SHA-256 指纹、可在代理 URL 和 CA 下载 URL 间切换的终端二维码和安全提示；CA 下载 HTTP 服务仅在 IP 模式启动。
- 🍎 **系统代理**：macOS 的 `system` 模式会临时接管手动 HTTP/HTTPS/SOCKS 系统代理，退出、Ctrl-C 或 SIGTERM 时恢复；设置前会保存恢复状态。
- 🧦 **SOCKS5 接入**：`system` 模式和 `ip` 正向模式都会启动 SOCKS5 监听器，仅支持 TCP CONNECT；80/443/8080/8443 端口的连接桥接到 HTTP 代理并复用 HTTPS MITM/WebSocket 捕获，其余端口直接透明转发。

## ⚡ 快速开始

```sh
cargo build --release

# 创建 ~/.reqlog、生成自签 CA，并安装为系统信任（需要系统授权）
./target/release/reqlog init

# 系统模式：管理 macOS 手动 HTTP/HTTPS/SOCKS 系统代理
./target/release/reqlog tui --mode system

# IP 模式：先显示接入引导，由其他设备或 app 把 HTTP 代理指向本机
./target/release/reqlog tui --mode ip

# 无界面捕获：不进入 TUI，按行输出捕获的请求 JSON（默认 stdout，可用 --output 写入文件）
# 只有传入 --decrypt 才会使用 reqlog CA 解密 HTTPS
./target/release/reqlog capture --mode ip --decrypt

# 按条件筛选：只输出 content:json 的请求
./target/release/reqlog capture --decrypt --filter 'content:json'

# 不依赖 CA 的纯隧道转发（默认行为）：CONNECT 原样转发（设置 --upstream 时经上游代理），不做 HTTPS 解密
./target/release/reqlog capture --mode ip --upstream http://127.0.0.1:7897

# 删除全部 reqlog 数据，并移除当前 CA 的系统信任
./target/release/reqlog reset
```

CA 也可以手动导入客户端。下载证书不等于信任：必须把 CA 安装到系统信任库、浏览器信任库或 app 自己的信任库，并显式信任。使用自带证书库或证书固定的 app 可能需要单独配置，部分 app 在固定证书时无法抓包。

**iPhone / iPad 特别注意**：在 Safari 里打开 CA 下载页并安装描述文件后，还必须进入 **“设置 → 通用 → 关于本机 → 证书信任设置”**，打开 `reqlog CA` 的**完全信任**开关。仅安装证书不等于信任；不打开这个开关，HTTPS 请求会被系统拒绝。这是 iOS/iPadOS 专属设置，Android 没有这个菜单。

## 🧭 命令

| 命令 | 作用 |
| --- | --- |
| `reqlog init [--renew-ca]` | 创建目录、生成 CA 并安装为系统信任；`--renew-ca` 显式重建后再安装。 |
| `reqlog tui [--mode system\|ip] [--save-session] [--upstream <URL>] [--load-session <ID\|PATH>]` | 启动代理并进入 TUI，默认 `system`；传入 `--save-session` 时保存本次会话；传入 `--upstream` 时串接上游代理；传入 `--load-session <ID\|PATH>` 时离线打开已有会话（可填会话 ID、唯一 ID 前缀、`latest` 或 JSONL 路径；不启动代理，不能与 `--save-session` 或 `--upstream` 同时使用）。 |
| `reqlog capture [--mode system\|ip] [--upstream <URL>] [--decrypt] [--output <PATH>] [--filter <EXPR>]` | 无界面启动代理并按行输出完成的记录为 JSONL。默认不做 HTTPS 解密，不依赖、不生成、不安装也不提供 CA：CONNECT 流量原样转发到目标（设置 `--upstream` 时经上游代理），HTTPS 记录只保留 CONNECT 目标域名，明文 HTTP 请求与正文仍会完整捕获。传入 `--decrypt` 时使用 reqlog CA 启用 HTTPS MITM 解密。 |
| `reqlog reset` | 移除当前 CA 的系统信任，并递归删除 `~/.reqlog`。 |

系统模式仅支持 macOS；其他平台请使用 `--mode ip`。

## 🧩 模式与隔离

- `system` 模式监听 `system_listen`（`127.0.0.1:28600`，HTTP/HTTPS）和 `system_socks_listen`（`127.0.0.1:28601`，SOCKS5），用于 macOS 的系统代理接入；不启动 CA 下载服务。
- `ip` 模式正向监听 `ip_listen`（`0.0.0.0:28600`，HTTP/HTTPS）和 `ip_socks_listen`（`0.0.0.0:28601`，SOCKS5），启动 CA 下载服务（`0.0.0.0:28602`）；适合只抓某个 app 或跨设备。两种模式共用相同的端口号，只是绑定地址不同。IP 模式是显式 HTTP/SOCKS5 代理，不是 VPN/透明代理；不遵守代理设置、固定证书或使用 HTTP/3/QUIC 的 app 可能无法抓取（见 [FAQ](docs/faq.zh-CN.md)）。
- 默认不保存会话；传入 `--save-session` 时，每次 TUI 启动创建一个新的 `<session-id>.jsonl`，旧会话文件保留。
- 使用 `reqlog tui --load-session <session-id>` 可离线查看已保存会话；也可只输入唯一 ID 前缀，或用 `reqlog tui --load-session latest` 打开最新会话；显式 JSONL 路径仍可用。不会启动代理、系统代理或自动保存，`--mode` 被忽略，模式取会话文件头部。
- 未选中的模式不会监听对应端口。

## 📡 IP 模式接入引导

`reqlog tui --mode ip` 启动后先显示接入引导，按 `Enter` 进入请求列表。引导会显示：

- 本机所有检测到的局域网 IPv4 地址和网卡名（如 `en0`），按 `a` 切换引导、URL 和二维码使用的地址；
- HTTP 代理端口和 SOCKS5 代理端口，以及按平台区分的代理配置步骤（iOS Wi-Fi 设置不支持 SOCKS5，需在 App 内配置）；
- HTTP/SOCKS5 代理设置方法，以及可按 `e` 复制的 `export HTTP_PROXY=...` / `HTTPS_PROXY=...` 命令；
- CA 下载页面 URL、CA SHA-256 指纹和终端二维码；CA 下载页同样显示指纹和分平台的安装/信任步骤；
- 代理 URL 与 CA 下载 URL 的二维码（默认显示 CA，按 `t` 切换，始终显示、不随流量隐藏）；
- IP 模式的客户端连通性显示在顶部状态栏：收到客户端流量后显示最近客户端 IP 与 HTTP/SOCKS5/CA 计数，如 `client:192.168.1.23 http:1 socks:0 ca:0`；未收到流量时显示 `http:0 socks:0 ca:0`，空间不足时退化为 `client:<IP>`；
- 同一局域网、安装/信任 CA 等步骤；
- 无认证代理的安全提示。

如果只绑定回环地址、没有可用局域网地址、二维码放不下，或 CA 下载服务端口被占用，引导会保留 URL 并给出警告或错误；按 `Enter` 仍可进入请求列表。CA 下载服务会继续运行到 TUI 退出。

## 🎮 TUI 操作

- `q` / `Ctrl-C`：退出并恢复终端（系统模式下同时恢复系统代理）。
- `?`：打开/关闭快捷键与过滤语法帮助浮层（`Esc` 或 `q` 也可关闭）。
- `Enter` / `Esc`（引导页）：返回进入引导页前的视图（启动时进入请求列表）；引导页支持 `↑`/`↓`（或 `j`/`k`）、`PgUp`/`PgDn`、`Home`/`End` 滚动，也支持 `a` 切换本机网卡地址、`r` 录制、`x` 清空确认、`c` 清屏、`/` 切回列表并进入过滤编辑、`?` 帮助、`i` 统计；在列表或详情中按 `g` 可重新打开引导页（仅 IP 模式可用）。
- 引导页中 `t` 在代理 URL 与 CA 下载 URL 的二维码之间切换，`a` 在所有检测到的本机地址之间切换并同步更新 URL、二维码和选择提示，`e` 一键复制 `export HTTP_PROXY=...` / `export HTTPS_PROXY=...` 环境变量命令。
- 启动时底部显示本次的 `New session: <session-id>`；传入 `--save-session` 时对应 `sessions/<session-id>.jsonl`，否则没有会话文件；上次运行的记录不会加载。
- `r`：开始/暂停录制。`ip` 模式启动后自动开始录制，`system` 模式启动时暂停。
- 列表位置与跟随：列表标题显示 `Requests 当前选中/可见数`（如 `12/500`），过滤/搜索时附带 `(匹配数/总数)`；默认停在第一条并隐式跟随最新记录，离开顶部即显示 `frozen` 并保持选中项，回到顶部恢复 `follow`。`F` 显式切换冻结/跟随：冻结后新记录不会改变当前选中项；恢复跟随时回到顶部并选中最新记录（若当前按耗时排序会切回最新排序）。
- `o`：循环切换列表排序 `最新 / 耗时 ↓ / 耗时 ↑ / 状态码 ↓ / 响应大小 ↓ / 响应大小 ↑`；状态码降序会把 5xx/4xx 等异常状态排在前面；耗时、状态码或响应大小缺失的记录始终排在最后，相同值保持最新在前；非默认排序时列表标题显示 `· duration ↓` / `· status ↓` / `· size ↓` 等标记，不自动跟随最新记录并显示 `frozen`。
- `i`：打开/关闭「Session & runtime statistics」浮层（`Esc`/`q` 也可关闭）：`Runtime` 区域显示系统 CPU 使用率与逻辑 CPU 数、系统已用/总内存、reqlog 进程 PID、CPU 使用率（占全部 CPU 与单核口径）和 RSS 内存，并约每秒刷新；会话区域显示总数、已完成/进行中/错误数、慢请求数（≥500ms）与极慢请求数（≥2000ms）、响应流量总字节数，以及按 host 聚合的数量、错误、慢请求和响应字节（按数量/流量排序）。支持 `↑`/`↓`（或 `j`/`k`）、`PgUp`/`PgDn`（按浮层视口高度翻页）、`Home`/`End` 滚动。
- 已完成请求耗时 ≥500ms 标黄、≥2000ms 标红，Pending 请求耗时显示 `-`；详情区域右下角显示当前首行/总行数（按当前折行后的视觉行计算）。
- `x`：清空当前请求列表；按 `y`/`Y` 确认，`n`/`N`/`Esc` 取消（确认状态下 `q` 直接退出）；清空不会停止转发，也不会改变录制状态。
- `c`：只清空当前屏幕上的请求列表，不需要确认；不会停止转发或改变录制状态。
- `/`：编辑过滤条件（详情中会先返回列表）；输入中 `Enter` 结束编辑并保留条件，`Esc` 清空并退出编辑。过滤只影响显示，不修改会话。
- `f`：在列表视图循环切换过滤预设（all / errors / pending / slow / 4xx / 5xx）。
- `e`：打开 Export / Copy 菜单；菜单内 `↑`/`↓`（或 `j`/`k`）选择、`Enter` 执行、数字键 `1`–`6` 直接执行对应项、`Esc`/`q` 取消。菜单项：复制响应体、响应头、请求体或完整请求+响应文本；保存请求体/响应体到当前目录 `reqlog-<id>-<request|response>.body`（保存的是解码/解压后的字节；二进制正文复制会提示改用保存）。
- 列表中 `↑`/`↓`、`j`/`k`、`PgUp`/`PgDn`、`Home`/`End` 选择/翻页，`Enter` 打开详情，`Esc` 清除已应用的搜索；终端较窄时会自动隐藏次要列。`TYPE` 列按连接类型与响应 `Content-Type`（缺失时回退请求头）显示 `JSON`、`XML`、`DOC`（HTML）、`FORM`、`TEXT`、`BIN`、`WS` 或 `TUN`。
- 详情中 `←`/`→`、`h`/`l`、`Tab`/`Shift-Tab` 切换标签页（Structured 面板激活 JSON 树时，`←`/`→`、`h`/`l` 改为折叠/展开或父子移动，仍可用 `Tab`/`Shift-Tab` 切换标签页），`↑`/`↓`（或 `j`/`k`）、`PgUp`/`PgDn`、`Home`/`End` 滚动（长行默认按终端宽度折行，翻页按当前视口高度），`Esc` 返回列表。
- 详情中 `w` 切换自动换行/不换行，不换行时 `H`/`L` 横向滚动；`[` / `]` 查看上一条/下一条记录并保持当前标签页与换行模式。
- WebSocket 面板：非 WebSocket 记录的标签页灰显为 `WebSocket (n/a)`；消息帧头按方向着色（客户端→服务端 / 服务端→客户端），`↑`/`↓`（或 `j`/`k`）选择单帧并用 `>` 标记（自动滚动到该帧），`d` 循环方向过滤 `all / client → server / server → client`，`p` 复制选中帧负载文本（二进制帧为十六进制预览）。
- `y`：在列表或详情中把当前请求复制为可执行的 `curl` 命令（本地会话优先使用 `pbcopy`/`wl-copy`/`xclip`/`xsel`，SSH/mosh 会话或无可用命令时回退 OSC 52）：固定原始 HTTP 版本（`--http1.0`/`--http1.1`/`--http2`/`--http3`），反向代理记录使用 `upstream_url` 并在 Host 重写时替换 `Host` 头；包含方法、请求头和请求正文；原请求缺少 `User-Agent`/`Accept`/`Content-Type`/`Expect` 时用空 `-H` 抑制 curl 默认头；跳过 `Content-Length`、`Connection`（及其列出的逐跳头）、`Transfer-Encoding`、`Proxy-*`、`Keep-Alive`、`TE`、`Trailer`、`Upgrade` 和 HTTP/2 伪头（WebSocket 记录保留 `Connection`/`Upgrade` 握手头）；小文本正文直接内嵌，二进制正文通过 `base64 -d` 管道，超过 32 KiB 的正文使用 base64 heredoc 经标准输入传给 curl；正文解码失败或截断时附带注释说明（截断时包含已捕获/总字节数）。
- `R`：在列表或详情中重放当前 HTTP 请求。正向模式按当前直连或 `--upstream` 上游路由发送，反向模式按当前反向上游 URL 与 Host 保留策略重写；沿用原方法、请求头和已捕获的请求正文（跳过 `Host`、`Content-Length`、`Connection` 及逐跳头，自动计算正文长度）。新记录先以待处理状态加入会话（即使录制已暂停也会新增），完成后更新状态码、响应头、正文和耗时；失败时生成 `502` 错误记录。新记录的 `Client address` 显示为 `replay`，底部消息提示重放开始与结果；WebSocket/隧道记录不支持重放，离线 `--load-session` 会话因没有活动代理/上游也无法重放。
- `s`：搜索。列表中搜索请求的 URL、方法、状态、headers、body 和 WebSocket 消息，并在列表单元格中高亮匹配片段；详情中在当前标签页内高亮匹配并可用 `n`/`N` 跳到下一个/上一个匹配，底部显示 `match 当前/总数`。搜索输入中按 `↑`/`↓` 召回历史查询（超过最新一条后恢复原草稿）；`Ctrl-T` 切换区分大小写（状态栏显示 `[Aa]`），`Ctrl-R` 切换正则模式（显示 `[.*]`，正则按字段逐个匹配使 `^`/`$` 作用于字段）；无效正则会显示错误并暂时禁用搜索过滤。`Enter` 应用并记录搜索历史，`Esc` 清除。
- 过滤和搜索输入支持 `←`/`→`、`Home`/`End` 移动光标，`Backspace`/`Delete` 删除字符，`Ctrl-U` 清空整行、`Ctrl-W` 删除前一个词，并支持粘贴多字符文本。

过滤支持 `method:<METHOD>`、`status:<CODE|4xx|400-499>`、`host:<HOST>`、`url:<TEXT>`、`size:<比较>（如 >1mb）`、`duration:<比较>（如 >=500ms）`、`state:<pending|completed|error>`、`content:<json|xml|doc|form|text|bin|ws|tun|unknown>`、`header:<TEXT>`、`body:<TEXT>` 和裸词（等价于 `url:`）；任意条件前加 `!` 表示取反；多个条件为 AND，不区分大小写。

## 🔍 详情与结构化查看

详情页有五个标签页：

- `Overview`：请求摘要、时间线、连接信息、错误。
- `Request`：请求行、请求头、请求 body；JSON 和 XML/HTML body 会美化显示。
- `Response`：响应状态、响应头、响应 body；JSON 和 XML/HTML body 会美化显示。
- `Structured`：解析后的结构化内容，包括 URL query 参数、请求/响应 cookies、表单字段、multipart parts、JSON 树，以及 XML/HTML 美化结果。JSON 树节点带 `▾`/`▸` 折叠标记，`↑`/`↓`（或 `j`/`k`）在可见节点间移动并自动滚动到选中节点，`←`/`→`（或 `h`/`l`）折叠/展开或移动到父/子节点，`Enter`/空格切换折叠，`>` 标记当前节点。
- `WebSocket`：WebSocket/WSS 握手记录和双向消息，包括消息方向、类型、相对耗时、负载和 Close 状态码；支持方向过滤、按方向着色、帧选择与单帧负载复制。

JSON 美化使用标准缩进；JSON 树会展开嵌套的 object/array 并标注类型和节点数量。表单支持 `application/x-www-form-urlencoded` 和 `multipart/form-data`；cookies 会解析 `Cookie` 与 `Set-Cookie` 的属性。解析失败时会显示错误说明，不会隐藏原始 body。

详情正文使用语义配色：标题、字段名、headers、JSON 键/字符串/数字/布尔值、JSON 树节点、XML/HTML 标签和搜索匹配分别着色，便于快速扫读。

## 🔗 上游代理

默认情况下 reqlog 直连目标服务器。需要用现有代理访问网络时，可以用 `--upstream` 显式指定 HTTP 或 SOCKS5 上游代理：

```sh
./target/release/reqlog tui --mode system --upstream http://127.0.0.1:7897
./target/release/reqlog tui --mode ip --upstream socks5://127.0.0.1:7897
```

支持 `http://`、`socks5://` 和 `socks5h://`。代理认证、HTTPS 上游代理以及带路径、查询或片段的上游 URL 暂不支持。该设置作用于 `system` 和 `ip` 正向模式中的 HTTP/HTTPS 与 WebSocket 出站连接；`system` 模式仍会把系统代理临时指向 reqlog，再把 reqlog 的出站连接交给上游代理。

## ⚙️ 内置行为

当前构建固定使用正向代理；`reqlog tui` 会解密 HTTPS，`reqlog capture` 默认在不依赖 CA 的情况下按隧道转发 CONNECT 流量，传入 `--decrypt` 才启用 HTTPS 解密。反向代理、HTTP/3 反向入口、Host 保留和上游 TLS 校验开关等只作为内部代码路径存在，不提供运行时配置或命令行入口；端口和捕获限额使用固定常量。自动保存通过 `reqlog tui --save-session` 开启。HTTP/3 正向捕获不在普通 HTTP 代理的能力范围内（QUIC 使用 UDP，需要 VPN/透明代理）。

## 📌 固定常量与数据

- 数据根目录固定为 `~/.reqlog`；`reqlog init` 创建 `state/` 和 CA。
- 固定常量：系统监听 `127.0.0.1:28600`、系统 SOCKS5 监听 `127.0.0.1:28601`、IP 监听 `0.0.0.0:28600`、IP SOCKS5 监听 `0.0.0.0:28601`、CA 下载服务 `0.0.0.0:28602`、正向代理、HTTPS 全部尝试解密、body 上限 5 MiB、记录上限 5000、内存预算 256 MiB、耗时高亮阈值 500ms/2000ms、会话保存默认关闭。
- 默认不创建 `sessions/` 目录或会话文件；传入 `--save-session` 后，每次 TUI 启动创建新的 `<session-id>.jsonl`，旧会话文件保留。
- 所有私有文件（CA 私钥和可能存在的旧会话文件）权限限制为 `0600`，数据目录为 `0700`。

## ❓ 常见问题（FAQ）

常见问题已拆分到 [docs/faq.zh-CN.md](docs/faq.zh-CN.md)，macOS 专属问题见 [docs/macos-faq.zh-CN.md](docs/macos-faq.zh-CN.md)。

## 💻 平台说明

- 系统代理管理目前仅支持 macOS；Linux/其他平台请使用 `--mode ip`。
- CA 信任安装支持 macOS 系统信任库和常见 Linux 信任库；具体失败时会打印手工恢复步骤。
- 仅键盘操作，不支持会话管理界面；可用 `--load-session <ID|PATH>` 离线打开保存的会话（传会话 ID、唯一前缀或 `latest` 即可，无需完整路径）。本地缺少系统剪贴板命令时复制内容会回退 OSC 52（需要终端支持）。

## 🛠️ 开发与测试

代码禁止 `unsafe`；Rust 文档注释使用中文，标识符、错误信息和测试断言消息保持英文。

```sh
cargo fmt --all --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

代理集成测试位于 `tests/`，覆盖 HTTP 转发、HTTPS MITM、CONNECT 直通、反向代理、HTTP/3 反向入口、WebSocket/WSS、SOCKS5 桥接和 CA 下载服务。
