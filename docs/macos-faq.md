# macOS FAQ

🌐 **English** | [简体中文](macos-faq.zh-CN.md)

Back to the [FAQ](faq.md) or the project [README](../README.md).

This page covers macOS system proxy and Safari WebSocket questions; the Safari WebSocket section also applies to iOS Safari.

## How do I remove a previously installed reqlog CA after deleting `~/.reqlog` or `ca.crt` on macOS?

Deleting the `~/.reqlog` directory does not automatically remove CA trust that has already been written to the system keychain. As long as the directory and certificate still exist, run:

```sh
./target/release/reqlog reset
```

If `ca.crt` has already been deleted manually, CA trust may still remain on the system, but this machine no longer has a certificate that can be used to uninstall it, so you need to clean it up manually:

1. Open "Keychain Access" → select "System" on the left → select "Certificates" as the category → search for `reqlog CA` → delete it. If it was also installed in the "login" keychain, delete it there as well.
2. You can also use Terminal:

```sh
security find-certificate -a -c "reqlog CA" -p /Library/Keychains/System.keychain > /tmp/reqlog-old-ca.pem
sudo security remove-trusted-cert -d /tmp/reqlog-old-ca.pem
sudo security delete-certificate -c "reqlog CA" /Library/Keychains/System.keychain
rm -f /tmp/reqlog-old-ca.pem
```

If multiple certificates share the same name, or `security delete-certificate -c "reqlog CA"` cannot uniquely identify the certificate, delete them one by one using SHA-256 fingerprints:

```sh
security find-certificate -a -Z -c "reqlog CA" /Library/Keychains/System.keychain
sudo security delete-certificate -Z <SHA-256 hash from above> /Library/Keychains/System.keychain
```

`find-certificate -Z` prints a `SHA-256 hash: ...` line for each matching certificate; replace the hash in the second command with the corresponding value. When multiple certificates remain, repeat for each hash. Removing only the trust setting does not delete the certificate from the keychain.

To confirm cleanup, none of the following commands should produce output:

```sh
security dump-trust-settings -d | grep -i 'reqlog CA'
security dump-trust-settings | grep -i 'reqlog CA'
security find-certificate -a -c "reqlog CA" /Library/Keychains/System.keychain
```

If `dump-trust-settings` produces no output but `find-certificate` still finds the certificate, the certificate object is still in the system keychain and only the trust setting is gone. Use the `security delete-certificate` command above to remove the certificate.

If the CA was installed into a browser's own trust store, such as Firefox, it must also be removed separately in the browser settings. If you still need reqlog after cleanup, run `reqlog init` again; it generates a new CA and installs it into system trust automatically (requires system authorization). Mobile apps still need to trust the CA separately.

## Why can't Safari's WebSocket traffic be captured?

Even with the system HTTP/HTTPS proxy enabled, Safari's WebSocket implementation may bypass the proxy and connect directly to the WebSocket service without going through reqlog. This has been reported for macOS Safari, iOS Safari, and `URLSessionWebSocketTask`. Even when the system proxy is configured correctly and ordinary HTTPS pages appear in reqlog, the WebSocket handshake may not appear.

See [Fiddler Everywhere's macOS Safari WebSocket capture notes](https://www.telerik.com/fiddler/fiddler-everywhere/documentation/knowledge-base/how-to-capture-websocket-from-safari), [relevant reports on the Apple Developer Forums](https://developer.apple.com/forums/thread/720575), and [Proxyman's iOS WebSocket capture notes](https://proxyman.com/posts/2019-10-18-WebSocket-Debugging). On macOS, `system` mode now also sets a system SOCKS proxy, giving Safari WebSocket connections that honor system SOCKS a chance to be captured; whether SOCKS is used depends on the macOS/Safari version. Comparing with Chrome/Firefox on the same Mac is still recommended; iOS Wi-Fi settings have no SOCKS proxy entry, so Safari on phones needs explicit app-level proxy configuration or a VPN/transparent proxy.
