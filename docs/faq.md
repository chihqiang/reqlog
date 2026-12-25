# Frequently Asked Questions (FAQ)

🌐 **English** | [简体中文](faq.zh-CN.md)

See the [README](../README.md) for project documentation.
For macOS-specific questions, see the [macOS FAQ](macos-faq.md).

## General Questions

### How do I completely remove reqlog data and CA trust?

```sh
./target/release/reqlog reset
```

The command first removes the current CA from system trust and then deletes the entire `~/.reqlog` directory. If the CA certificate is missing or uninstalling trust fails, data is not deleted. Do not delete `ca.crt` manually first; otherwise you can only remove the CA using the manual steps in the [macOS FAQ](macos-faq.md).

### Why does every TUI launch start with an empty session, and why does `~/.reqlog/sessions` not exist?

Every TUI launch starts a new empty session and does not restore old records. `--save-session` is not passed by default, so the `sessions/` directory and session files are not created; when passed, only this new session is saved and old records are still not loaded.

### Why is the list still there after pressing `x`?

`x` only enters the confirmation state and shows a confirmation prompt at the bottom; pressing `y` clears the list, while `n` or `Esc` cancels. If recording is still active, new requests continue to appear in the list after clearing; to stop recording new requests, press `r` to pause first. To clear only the current list, press `c` directly.

### Why does a WebSocket record stay pending and the `WebSocket` tab show no messages?

A WebSocket record is created as `pending` when the handshake request arrives; only after the upstream WebSocket handshake succeeds does the record become `completed`, show `101`, and start saving messages. If there are never any messages, the target service usually cannot be reached, for example because the service is unavailable, the domain or network is unreachable, upstream TLS verification fails, or the target is only reachable through another proxy.

reqlog connects directly to upstream by default and does not automatically inherit the system's previous HTTP/SOCKS proxy; if the target is only reachable through an existing proxy, you can explicitly chain it with `--upstream`. You can also first check whether the test page really keeps the connection open and try a directly reachable WSS URL, such as `wss://ws.postman-echo.com/raw`. Bidirectional messages appear in the `WebSocket` tab only when the record state becomes `completed`, the status code shows `101`, and the test page keeps the connection open.

### Why can't I capture an app on my phone with `--mode ip`?

IP mode is an explicit HTTP/SOCKS5 proxy. It does not modify your phone's network settings and is not a VPN or transparent proxy. Only apps that respect proxy settings send their traffic to reqlog. Check the following first:

1. The phone and computer are on the same Wi-Fi, and the phone is not using cellular data or a VPN. Set the Wi-Fi HTTP proxy to the LAN IP and `ip_listen` port shown in the terminal guide (default 28600), not `127.0.0.1`. The guide page lists all detected local addresses and interface names; if the displayed address is not on the phone's subnet, press `a` to switch before configuring. Apps that need SOCKS5 can use the SOCKS5 address shown in the guide (default port 28601); iOS Wi-Fi manual proxy settings have no SOCKS5 entry, so configure it inside the app separately.
2. The computer firewall allows reqlog; the status bar shows `recording` (IP mode starts recording automatically after startup). The top status bar in IP mode shows client connectivity, such as `client:192.168.1.23 http:1 socks:0 ca:0` (`http`/`socks`/`ca` are the HTTP proxy request, SOCKS5 connection, and CA download request counts respectively); if it shows `http:0 socks:0 ca:0`, client traffic has not reached reqlog yet, so check Wi-Fi, proxy address/port, and the firewall first.
3. Use the phone browser to visit a plain HTTP page (such as `http://neverssl.com/`). A request should appear in the list; if not, it is a proxy chain or firewall issue, not a certificate issue.
4. Open the CA download URL from the guide page to install the certificate. **On iOS you must also go to Settings → General → About → Certificate Trust Settings and turn on Full Trust for `reqlog CA`**; installing the profile in Safari alone is not enough. The CA download page also shows the SHA-256 fingerprint and platform-specific steps; compare the fingerprint with the one in the terminal guide before trusting it (that page uses plain HTTP). Apps on Android 7+ usually trust only system CAs, so a user-installed CA may not work for many apps.
5. If browser HTTPS traffic is captured but a particular app still has no records, that app is bypassing the system proxy or using certificate pinning, HTTP/3 (QUIC), or another path unsupported by the current forward IP proxy. Capturing traffic that bypasses the proxy requires VPN/transparent-proxy-level capture and is outside the current HTTP proxy mode.
