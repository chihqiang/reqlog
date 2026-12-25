# macOS 常见问题

🌐 [English](macos-faq.md) | **简体中文**

返回 [常见问题（FAQ）](faq.zh-CN.md) 或项目 [README](../README.zh-CN.md)。

本页包含 macOS 系统代理和 Safari WebSocket 相关问题；Safari WebSocket 部分也适用于 iOS Safari。

## macOS 上删除了 `~/.reqlog` 或 `ca.crt` 后，如何移除之前安装的 reqlog CA？

删除 `~/.reqlog` 目录不会自动取消已经写入系统钥匙串的 CA 信任。只要目录和证书还在，应直接运行：

```sh
./target/release/reqlog reset
```

如果 `ca.crt` 已经被手工删除，系统里可能还留着 CA 信任，但本机已经没有可用于卸载的证书，需要手工清理：

1. 打开“钥匙串访问” → 左侧选择“系统” → 类别选择“证书” → 搜索 `reqlog CA` → 删除。若“登录”钥匙串中也安装过，也一并删除。
2. 也可以用终端：

```sh
security find-certificate -a -c "reqlog CA" -p /Library/Keychains/System.keychain > /tmp/reqlog-old-ca.pem
sudo security remove-trusted-cert -d /tmp/reqlog-old-ca.pem
sudo security delete-certificate -c "reqlog CA" /Library/Keychains/System.keychain
rm -f /tmp/reqlog-old-ca.pem
```

如果出现多个同名证书，或者 `security delete-certificate -c "reqlog CA"` 无法唯一确定证书，可以用 SHA-256 指纹逐个删除：

```sh
security find-certificate -a -Z -c "reqlog CA" /Library/Keychains/System.keychain
sudo security delete-certificate -Z <上面的 SHA-256 哈希> /Library/Keychains/System.keychain
```

`find-certificate -Z` 会为每个匹配的证书输出一行 `SHA-256 hash: ...`；把对应哈希替换到第二条命令中执行。有多个残留证书时，对每个哈希重复执行。只移除信任设置不会删除钥匙串里的证书。

确认是否已经清理干净，下面几条命令都没有输出就表示系统信任设置和系统钥匙串里已经找不到 `reqlog CA`：

```sh
security dump-trust-settings -d | grep -i 'reqlog CA'
security dump-trust-settings | grep -i 'reqlog CA'
security find-certificate -a -c "reqlog CA" /Library/Keychains/System.keychain
```

如果 `dump-trust-settings` 没有输出、但 `find-certificate` 仍能查到证书，说明证书对象还在系统钥匙串中、只是信任设置已经不存在。需要继续用上面的 `security delete-certificate` 命令删除证书。

如果曾把 CA 安装到 Firefox 等浏览器自己的信任库，还需要在浏览器设置里单独删除。清理后如果还需要使用 reqlog，重新运行 `reqlog init`；它会生成新的 CA 并自动安装系统信任（需要系统授权）。移动端 app 仍需单独信任 CA。

## 为什么 Safari 的 WebSocket 抓不到？

Safari 的 WebSocket 实现即使开启了系统 HTTP/HTTPS 代理，也可能绕过代理直接连接 WebSocket 服务，不经过 reqlog。macOS Safari、iOS Safari 和 `URLSessionWebSocketTask` 都有相关报告。即使系统代理设置正确、普通 HTTPS 页面能在 reqlog 中看到，WebSocket 握手也可能不出现。

可参考 [Fiddler Everywhere 的 macOS Safari WebSocket 抓包说明](https://www.telerik.com/fiddler/fiddler-everywhere/documentation/knowledge-base/how-to-capture-websocket-from-safari)、[Apple 开发者论坛的相关报告](https://developer.apple.com/forums/thread/720575) 和 [Proxyman 的 iOS WebSocket 抓包说明](https://proxyman.com/posts/2019-10-18-WebSocket-Debugging)。macOS 的 `system` 模式现在会额外设置系统 SOCKS 代理，让遵守系统 SOCKS 的 Safari WebSocket 连接有机会被捕获；是否走 SOCKS 取决于 macOS/Safari 版本。仍建议用同一台 Mac 上的 Chrome/Firefox 做对照测试；iOS 的 Wi-Fi 设置没有 SOCKS 代理入口，因此手机端 Safari 需要 App 内显式配置代理或 VPN/透明代理。
