# 🚀 reqlog

🌐 **English** | [简体中文](README.zh-CN.md)

[![CI](https://github.com/chihqiang/reqlog/actions/workflows/check.yml/badge.svg?branch=main)](https://github.com/chihqiang/reqlog/actions/workflows/check.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-1.100%2B-orange.svg)](https://www.rust-lang.org/)

`reqlog` is a terminal HTTP/HTTPS debugging proxy: when started, it runs a proxy and a TUI at the same time so requests are visible in real time.

## 📦 Installation

On macOS, you can install the latest release directly with [install.sh](install.sh):

```sh
curl -fsSL https://raw.githubusercontent.com/chihqiang/reqlog/main/install.sh | bash
```

It installs to `/usr/local/bin` by default and uses `sudo` when the directory is not writable. The script downloads the release for your architecture and verifies `checksums.txt`.

To pin a version or install to another directory:

```sh
curl -fsSL https://raw.githubusercontent.com/chihqiang/reqlog/main/install.sh | REQLOG_VERSION=v0.0.1 bash
curl -fsSL https://raw.githubusercontent.com/chihqiang/reqlog/main/install.sh | REQLOG_INSTALL_DIR="$HOME/.local/bin" bash
```

After installation:

```sh
reqlog init
reqlog tui --mode system
```

The install script supports macOS only; on other platforms, build from source.

## ✨ Key Features

- 🌐 **Forward proxy**: supports HTTP forwarding and HTTPS MITM decryption.
- 🔌 **WebSocket / WSS**: records handshakes and displays bidirectional text, binary, and control messages; WSS reuses the HTTPS MITM path.
- 🔗 **Upstream proxy**: `--upstream` routes outbound HTTP/HTTPS and WebSocket connections to the target server through another HTTP or SOCKS5 proxy.
- 🔁 **Request replay**: press `R` in the list or detail view to replay the selected request through the current proxy outbound route (including an `--upstream` proxy or reverse-proxy upstream) and create a new pending/completed/error record for response comparison.
- 📐 **Built-in constants**: ports, directions, limits, and similar settings use fixed constants in the code.
- 🧩 **Two access modes**: `system` and `ip` use their own listen ports; the session file header records the mode, records are not mixed, and you cannot switch modes within one process.
- 🖥️ **TUI detail view**: five tabs — Overview / Request / Response / Structured / WebSocket; supports full-text search, JSON pretty-printing and JSON tree, XML/HTML pretty-printing, and form/cookie/multipart parsing; recording is paused by default in `system` mode and starts automatically in `ip` mode.
- 📊 **Session and runtime statistics**: press `i` in the TUI to toggle the statistics overlay, showing system CPU/memory, reqlog process PID/CPU/RSS memory, plus session totals, state distribution, slow requests, response traffic, and a per-host breakdown; resource information refreshes about once per second.
- 💾 **Session saving**: `reqlog tui --save-session` creates a new `<session-id>.jsonl` on each launch; no session file is created by default, old session files are kept, and old records are not restored.
- 🧹 **Full reset**: `reqlog reset` deletes the entire `~/.reqlog` directory (CA, state, and old sessions) and attempts to remove the current CA from the system trust store.
- 🔐 **Automatic CA management**: `reqlog init` generates a CA and installs it into system trust; the TUI generates a missing CA automatically at startup, and the private key has mode `0600`.
- 📡 **IP mode connection guide**: shows the proxy address and copyable proxy environment variable commands, the CA download URL and SHA-256 fingerprint, terminal QR codes switchable between the proxy URL and CA download URL, and security warnings; the CA download HTTP service runs only in IP mode.
- 🍎 **System proxy**: on macOS, `system` mode temporarily takes over the manual HTTP/HTTPS/SOCKS system proxy and restores it on exit, Ctrl-C, or SIGTERM; the recovery state is saved before making changes.
- 🧦 **SOCKS5 access**: both `system` mode and `ip` forward mode start a SOCKS5 listener that supports TCP CONNECT only; connections to ports 80/443/8080/8443 are bridged to the HTTP proxy and reuse HTTPS MITM/WebSocket capture, while connections to other ports are transparently forwarded.

## ⚡ Quick Start

```sh
cargo build --release

# Create ~/.reqlog, generate a self-signed CA, and install it into system trust (requires system authorization)
./target/release/reqlog init

# System mode: manage the macOS manual HTTP/HTTPS/SOCKS system proxy
./target/release/reqlog tui --mode system

# IP mode: show the connection guide first, so other devices or apps can point their HTTP proxy to this machine
./target/release/reqlog tui --mode ip

# Headless capture: do not enter the TUI; print captured request JSON as JSON lines (stdout by default, or write to a file with --output)
# HTTPS is decrypted with the reqlog CA only when --decrypt is passed
./target/release/reqlog capture --mode ip --decrypt

# Filter by condition: output only requests with content:json
./target/release/reqlog capture --decrypt --filter 'content:json'

# Tunnel-only proxy without a CA (default): forward CONNECT as-is (through the upstream proxy when set), no HTTPS decryption
./target/release/reqlog capture --mode ip --upstream http://127.0.0.1:7897

# Delete all reqlog data and remove the current CA from system trust
./target/release/reqlog reset
```

You can also import the CA manually into clients. Downloading a certificate is not the same as trusting it: you must install the CA into the system trust store, a browser trust store, or an app's own trust store and explicitly trust it. Apps that use their own certificate stores or certificate pinning may need separate configuration, and some apps cannot be captured at all when certificates are pinned.

**Special note for iPhone / iPad**: after opening the CA download page in Safari and installing the profile, you must also go to **Settings → General → About → Certificate Trust Settings** and enable **Full Trust** for `reqlog CA`. Installing the certificate alone is not the same as trusting it; without turning on this switch, HTTPS requests will be rejected by the system. This is an iOS/iPadOS-specific setting; Android has no such menu.

## 🧭 Commands

| Command | Purpose |
| --- | --- |
| `reqlog init [--renew-ca]` | Create directories, generate the CA, and install it into system trust; `--renew-ca` rebuilds it first and then installs the new CA. |
| `reqlog tui [--mode system\|ip] [--save-session] [--upstream <URL>] [--load-session <ID\|PATH>]` | Start the proxy and enter the TUI (defaults to `system`); `--save-session` saves this session; `--upstream` chains an upstream proxy; `--load-session <ID\|PATH>` opens an existing session offline (accepts a session ID, unique ID prefix, `latest`, or a JSONL path; does not start the proxy and cannot be combined with `--save-session` or `--upstream`). |
| `reqlog capture [--mode system\|ip] [--upstream <URL>] [--decrypt] [--output <PATH>] [--filter <EXPR>]` | Start the proxy without the TUI and write completed records as JSONL. By default HTTPS is not decrypted and no CA is required, generated, installed, or served: CONNECT traffic is tunneled as-is to the target (through `--upstream` when set), so HTTPS records contain only the CONNECT target while plain HTTP requests and bodies are still captured. With `--decrypt`, HTTPS MITM is enabled using the reqlog CA. |
| `reqlog reset` | Remove the current CA from system trust and recursively delete `~/.reqlog`. |

System mode is supported on macOS only; on other platforms, use `--mode ip`.

## 🧩 Modes and Isolation

- `system` mode listens on `system_listen` (`127.0.0.1:28600`, HTTP/HTTPS) and `system_socks_listen` (`127.0.0.1:28601`, SOCKS5) for macOS system proxy access; it does not start the CA download service.
- `ip` forward mode listens on `ip_listen` (`0.0.0.0:28600`, HTTP/HTTPS) and `ip_socks_listen` (`0.0.0.0:28601`, SOCKS5), and starts the CA download service (`0.0.0.0:28602`); it is suitable for capturing a single app or traffic from other devices. Both modes share the same port numbers and differ only in bind addresses. IP mode is an explicit HTTP/SOCKS5 proxy, not a VPN or transparent proxy; apps that ignore proxy settings, pin certificates, or use HTTP/3/QUIC may not be captured (see [FAQ](docs/faq.md)).
- Sessions are not saved by default; with `--save-session`, each TUI launch creates a new `<session-id>.jsonl` and old session files are kept.
- Use `reqlog tui --load-session <session-id>` to view a saved session offline; you can also provide a unique ID prefix, or use `reqlog tui --load-session latest` to open the newest session; an explicit JSONL path is still supported. No proxy, system proxy, or auto-save is started, `--mode` is ignored, and the mode is taken from the session file header.
- The unselected mode does not listen on its ports.

## 📡 IP Mode Connection Guide

`reqlog tui --mode ip` shows the connection guide first and enters the request list when you press `Enter`. The guide displays:

- All detected LAN IPv4 addresses and interface names on this machine (such as `en0`); press `a` to switch the address used by the guide, URLs, and QR codes;
- The HTTP proxy port and SOCKS5 proxy port, plus platform-specific proxy configuration steps (iOS Wi-Fi settings do not support SOCKS5; configure it inside the app instead);
- How to configure the HTTP/SOCKS5 proxy, and the `export HTTP_PROXY=...` / `HTTPS_PROXY=...` commands that can be copied with `e`;
- The CA download page URL, CA SHA-256 fingerprint, and terminal QR code; the CA download page also shows the fingerprint and platform-specific installation/trust steps;
- QR codes for the proxy URL and CA download URL (CA is shown by default; press `t` to switch; they are always shown and do not hide when traffic arrives);
- IP mode client connectivity in the top status bar: after client traffic arrives, it shows the most recent client IP and HTTP/SOCKS5/CA counts, such as `client:192.168.1.23 http:1 socks:0 ca:0`; when no traffic has arrived, it shows `http:0 socks:0 ca:0`, and falls back to `client:<IP>` when space is insufficient;
- Steps such as using the same LAN and installing/trusting the CA;
- A security warning about running a proxy without authentication.

If only loopback addresses are bound, no LAN address is available, a QR code does not fit, or the CA download service port is already in use, the guide keeps the URLs and shows warnings or errors; you can still press `Enter` to enter the request list. The CA download service keeps running until the TUI exits.

## 🎮 TUI Controls

- `q` / `Ctrl-C`: quit and restore the terminal (also restores the system proxy in system mode).
- `?`: open/close the keyboard shortcuts and filter syntax help overlay (`Esc` or `q` also closes it).
- `Enter` / `Esc` (guide page): return to the view before the guide page (the request list at startup); the guide page supports `↑`/`↓` (or `j`/`k`), `PgUp`/`PgDn`, `Home`/`End` scrolling, and also `a` to switch local interface addresses, `r` to toggle recording, `x` clear confirmation, `c` clear screen, `/` to return to the list and edit the filter, `?` help, and `i` statistics; from the list or detail view, press `g` to reopen the guide page (IP mode only).
- On the guide page, `t` switches the QR code between the proxy URL and CA download URL, `a` cycles through all detected local addresses and updates URLs, QR codes, and selection hints together, and `e` copies the `export HTTP_PROXY=...` / `export HTTPS_PROXY=...` commands with one keypress.
- At startup, the bottom shows `New session: <session-id>` for this run; with `--save-session` this corresponds to `sessions/<session-id>.jsonl`, otherwise no session file is created; records from the previous run are not loaded.
- `r`: start/pause recording. Recording starts automatically after startup in `ip` mode and starts paused in `system` mode.
- List position and following: the list title shows `Requests selected/visible` (for example `12/500`), with `(matched/total)` when filtering or searching; by default the first row is selected and implicitly follows the newest record; leaving the top shows `frozen` and keeps the selection, and returning to the top restores `follow`. `F` explicitly toggles freeze/follow: when frozen, new records do not change the current selection; when following is restored, the view returns to the top and selects the newest record (switching back to newest sort if currently sorted by duration).
- `o`: cycle through list sort orders `newest / duration ↓ / duration ↑ / status ↓ / response size ↓ / response size ↑`; descending status puts abnormal statuses such as 5xx/4xx first; records missing duration, status, or response size always sort last, and equal values keep newest first; for non-default sorting, the list title shows markers such as `· duration ↓` / `· status ↓` / `· size ↓`, does not follow new records automatically, and shows `frozen`.
- `i`: open/close the "Session & runtime statistics" overlay (`Esc`/`q` also closes it): the `Runtime` section shows system CPU usage and logical CPU count, system used/total memory, reqlog process PID, CPU usage (both share of all CPUs and per-core basis), and RSS memory, refreshing about once per second; the session section shows totals, completed/in-progress/error counts, slow requests (≥500ms) and very slow requests (≥2000ms), total response traffic bytes, and per-host aggregated counts, errors, slow requests, and response bytes (sorted by count/traffic). Supports `↑`/`↓` (or `j`/`k`), `PgUp`/`PgDn` (page by the overlay viewport height), and `Home`/`End` scrolling.
- Completed request durations ≥500ms are highlighted in yellow and ≥2000ms in red; Pending requests show `-` for duration; the lower-right corner of the detail area shows the current first line/total lines (calculated from visual lines after wrapping).
- `x`: clear the current request list; press `y`/`Y` to confirm, `n`/`N`/`Esc` to cancel (`q` quits directly in confirmation state); clearing does not stop forwarding or change recording state.
- `c`: clear only the request list currently on screen without confirmation; does not stop forwarding or change recording state.
- `/`: edit filter conditions (in detail view it returns to the list first); while editing, `Enter` ends editing and keeps the filter, `Esc` clears the filter and exits editing. Filtering only affects display and does not modify the session.
- `f`: cycle through filter presets in the list view (all / errors / pending / slow / 4xx / 5xx).
- `e`: open the Export / Copy menu; inside the menu, use `↑`/`↓` (or `j`/`k`) to choose, `Enter` to run, number keys `1`–`6` to run the corresponding item directly, and `Esc`/`q` to cancel. Menu items: copy response body, response headers, request body, or full request + response text; save request/response body to `reqlog-<id>-<request|response>.body` in the current directory (saved bytes are decoded/decompressed; copying a binary body prompts you to use save instead).
- In the list, `↑`/`↓`, `j`/`k`, `PgUp`/`PgDn`, `Home`/`End` select/page, `Enter` opens details, and `Esc` clears the applied search; secondary columns are hidden automatically on narrow terminals. The `TYPE` column shows `JSON`, `XML`, `DOC` (HTML), `FORM`, `TEXT`, `BIN`, `WS`, or `TUN` based on the connection type and response `Content-Type` (falling back to request headers when missing).
- In the detail view, `←`/`→`, `h`/`l`, `Tab`/`Shift-Tab` switch tabs (when the Structured panel has the JSON tree active, `←`/`→`, `h`/`l` collapse/expand or move to parent/child and `Tab`/`Shift-Tab` still switches tabs), `↑`/`↓` (or `j`/`k`), `PgUp`/`PgDn`, `Home`/`End` scroll (long lines wrap to the terminal width by default, and paging uses the current viewport height), and `Esc` returns to the list.
- In the detail view, `w` toggles wrapping/no wrapping, and `H`/`L` scroll horizontally when wrapping is off; `[` / `]` view the previous/next record while keeping the current tab and wrap mode.
- WebSocket panel: for non-WebSocket records the tab is dimmed as `WebSocket (n/a)`; message frame headers are colored by direction (client → server / server → client); `↑`/`↓` (or `j`/`k`) selects a frame and marks it with `>` (automatically scrolling to that frame); `d` cycles the direction filter `all / client → server / server → client`; `p` copies the selected frame payload text (binary frames use a hex preview).
- `y`: in the list or detail view, copy the current request as an executable `curl` command (local sessions prefer `pbcopy`/`wl-copy`/`xclip`/`xsel`, falling back to OSC 52 for SSH/mosh sessions or when no command is available): fixes the original HTTP version (`--http1.0`/`--http1.1`/`--http2`/`--http3`); reverse-proxy records use `upstream_url` and replace the `Host` header when the host is rewritten; includes the method, request headers, and request body; when the original request lacks `User-Agent`/`Accept`/`Content-Type`/`Expect`, empty `-H` flags suppress curl defaults; skips `Content-Length`, `Connection` (and the hop-by-hop headers it lists), `Transfer-Encoding`, `Proxy-*`, `Keep-Alive`, `TE`, `Trailer`, `Upgrade`, and HTTP/2 pseudo-headers (WebSocket records keep the `Connection`/`Upgrade` handshake headers); small text bodies are inlined, binary bodies are piped through `base64 -d`, and bodies over 32 KiB are passed to curl via stdin using a base64 heredoc; when body decoding fails or is truncated, comments are included (truncation includes captured/total bytes).
- `R`: replay the current HTTP request in the list or detail view. Forward mode sends through the current direct or `--upstream` route, and reverse mode rewrites according to the current reverse upstream URL and host preservation policy; the original method, request headers, and captured request body are reused (skipping `Host`, `Content-Length`, `Connection`, and hop-by-hop headers, with body length calculated automatically). The new record is added to the session as pending first (even when recording is paused), and updates its status code, response headers, body, and duration on completion; on failure it creates a `502` error record. The new record's `Client address` shows `replay`, and bottom messages report replay start and result; WebSocket/tunnel records cannot be replayed, and offline `--load-session` sessions cannot be replayed because there is no active proxy/upstream.
- `s`: search. In the list, searches the request URL, method, status, headers, body, and WebSocket messages, highlighting matching fragments in list cells; in the detail view, highlights matches within the current tab and lets you jump to the next/previous match with `n`/`N`, showing `match current/total` at the bottom. In the search input, `↑`/`↓` recalls query history (going past the newest restores the draft); `Ctrl-T` toggles case sensitivity (status bar shows `[Aa]`), and `Ctrl-R` toggles regex mode (shows `[.*]`; regex matches each field individually so `^`/`$` apply to a field); invalid regexes show an error and temporarily disable search filtering. `Enter` applies the query and records it in history; `Esc` clears it.
- Filter and search inputs support `←`/`→`, `Home`/`End` to move the cursor, `Backspace`/`Delete` to delete characters, `Ctrl-U` to clear the whole line, `Ctrl-W` to delete the previous word, and pasting multi-character text.

Filters support `method:<METHOD>`, `status:<CODE|4xx|400-499>`, `host:<HOST>`, `url:<TEXT>`, `size:<comparison> (such as >1mb)`, `duration:<comparison> (such as >=500ms)`, `state:<pending|completed|error>`, `content:<json|xml|doc|form|text|bin|ws|tun|unknown>`, `header:<TEXT>`, `body:<TEXT>`, and bare words (equivalent to `url:`); prefix any condition with `!` to negate it; multiple conditions are ANDed and case-insensitive.

## 🔍 Detail and Structured Viewing

The detail page has five tabs:

- `Overview`: request summary, timeline, connection information, and errors.
- `Request`: request line, request headers, and request body; JSON and XML/HTML bodies are pretty-printed.
- `Response`: response status, response headers, and response body; JSON and XML/HTML bodies are pretty-printed.
- `Structured`: parsed structured content, including URL query parameters, request/response cookies, form fields, multipart parts, the JSON tree, and XML/HTML pretty-printing results. JSON tree nodes have `▾`/`▸` fold markers; `↑`/`↓` (or `j`/`k`) move between visible nodes and automatically scroll to the selected node; `←`/`→` (or `h`/`l`) collapse/expand or move to parent/child nodes; `Enter`/Space toggles folding; `>` marks the current node.
- `WebSocket`: WebSocket/WSS handshake records and bidirectional messages, including message direction, type, relative timing, payload, and Close status code; supports direction filtering, direction-based coloring, frame selection, and copying a single frame's payload.

JSON pretty-printing uses standard indentation; the JSON tree expands nested objects/arrays and labels types and node counts. Forms support `application/x-www-form-urlencoded` and `multipart/form-data`; cookies parse `Cookie` and `Set-Cookie` attributes. When parsing fails, an error explanation is shown and the original body is not hidden.

Detail bodies use semantic coloring: headings, field names, headers, JSON keys/strings/numbers/booleans, JSON tree nodes, XML/HTML tags, and search matches are colored separately for quick scanning.

## 🔗 Upstream Proxy

By default, reqlog connects directly to target servers. When network access must go through an existing proxy, specify an HTTP or SOCKS5 upstream proxy explicitly with `--upstream`:

```sh
./target/release/reqlog tui --mode system --upstream http://127.0.0.1:7897
./target/release/reqlog tui --mode ip --upstream socks5://127.0.0.1:7897
```

`http://`, `socks5://`, and `socks5h://` are supported. Proxy authentication, HTTPS upstream proxies, and upstream URLs with a path, query, or fragment are not supported for now. This setting applies to HTTP/HTTPS and WebSocket outbound connections in `system` and `ip` forward modes; `system` mode still points the system proxy at reqlog temporarily and then hands reqlog's outbound connections to the upstream proxy.

## ⚙️ Built-in Behavior

The current build is fixed to forward-proxy mode; `reqlog tui` decrypts HTTPS, while `reqlog capture` forwards CONNECT traffic as a tunnel without a CA by default and enables HTTPS decryption with `--decrypt`. Reverse proxy, HTTP/3 reverse entry, host preservation, and the upstream TLS verification switch exist only as internal code paths and have no runtime configuration or command-line entry points; ports and capture limits use fixed constants. Auto-saving is enabled with `reqlog tui --save-session`. HTTP/3 forward capture is outside the capability of a normal HTTP proxy (QUIC uses UDP and requires a VPN/transparent proxy).

## 📌 Fixed Constants and Data

- The data root is fixed at `~/.reqlog`; `reqlog init` creates `state/` and the CA.
- Fixed constants: system listen `127.0.0.1:28600`, system SOCKS5 listen `127.0.0.1:28601`, IP listen `0.0.0.0:28600`, IP SOCKS5 listen `0.0.0.0:28601`, CA download service `0.0.0.0:28602`, forward proxy, HTTPS decryption always attempted, body limit 5 MiB, record limit 5000, memory budget 256 MiB, duration highlight thresholds 500ms/2000ms, and session saving off by default.
- The `sessions/` directory and session files are not created by default; with `--save-session`, each TUI launch creates a new `<session-id>.jsonl` and old session files are kept.
- All private files (the CA private key and any legacy session files) are restricted to mode `0600`, and the data directory to `0700`.

## ❓ FAQ

Common questions are split into [docs/faq.md](docs/faq.md), and macOS-specific questions into [docs/macos-faq.md](docs/macos-faq.md).

## 💻 Platform Notes

- System proxy management is currently supported on macOS only; on Linux/other platforms use `--mode ip`.
- CA trust installation supports the macOS system trust store and common Linux trust stores; on failure, manual recovery steps are printed.
- Keyboard-only operation; there is no session management UI; use `--load-session <ID|PATH>` to open saved sessions offline (a session ID, unique prefix, or `latest` works without a full path). When no local system clipboard command is available, copying falls back to OSC 52 (terminal support required).

## 🛠️ Development and Testing

Unsafe code is forbidden; Rust doc comments are in Chinese, while identifiers, error messages, and test assertion messages remain in English.

```sh
cargo fmt --all --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

Proxy integration tests live in `tests/`, covering HTTP forwarding, HTTPS MITM, CONNECT passthrough, reverse proxy, HTTP/3 reverse entry, WebSocket/WSS, SOCKS5 bridging, and the CA download service.
