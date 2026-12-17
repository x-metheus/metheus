# macOS 系统代理需要应用自己适配吗？

**不一定。** 关键在于实际发出请求的网络库是否已经处理系统代理。如果它已覆盖所需行为，应用就可以省掉这层代码。判断时要区分“读到系统设置”和“为具体请求选出代理”。

## Apple 的默认行为

使用 `URLSession` 时，保持默认配置就会遵循系统设置。Apple 对 [`proxyConfigurations`](https://developer.apple.com/documentation/foundation/urlsessionconfiguration/proxyconfigurations)（默认空数组）和 [`connectionProxyDictionary`](https://developer.apple.com/documentation/foundation/urlsessionconfiguration/connectionproxydictionary)（默认 `NULL`）都明确写了这一点。这个保证适用于该会话的任务。其他网络库若调用 [`SCDynamicStoreCopyProxies`](https://developer.apple.com/documentation/systemconfiguration/scdynamicstorecopyproxies%28_%3A%29)，得到的是当前代理配置的键值对，仍需有代码把配置用于请求。

## 其他应用怎么做

- **Chromium** 的[浏览器代理服务](https://github.com/chromium/chromium/blob/0b43fb69e98da8e27847cf3aa840a7d76dea4d5c/chrome/browser/net/proxy_service_factory.cc#L34-L49)以系统配置为基础，允许浏览器偏好设置覆盖它。网络层在 [macOS 上选择 `ProxyConfigServiceMac`](https://github.com/chromium/chromium/blob/0b43fb69e98da8e27847cf3aa840a7d76dea4d5c/net/proxy_resolution/proxy_config_service.cc#L95-L105)，通过 `SCDynamicStoreCopyProxies` [读取并转换 HTTP、HTTPS 代理、自动配置脚本（PAC）地址及例外列表](https://github.com/chromium/chromium/blob/0b43fb69e98da8e27847cf3aa840a7d76dea4d5c/net/proxy_resolution/proxy_config_service_mac.cc#L45-L153)，还会[监听变化并重新读取配置](https://github.com/chromium/chromium/blob/0b43fb69e98da8e27847cf3aa840a7d76dea4d5c/net/proxy_resolution/proxy_config_service_mac.cc#L236-L262)。
- **Firefox** 的 [HTTP 通道](https://github.com/mozilla-firefox/firefox/blob/4be2d223d1d8242bf8e269df32b9edd3e2004577/netwerk/protocol/http/nsHttpChannel.cpp#L4416-L4438)把代理解析交给协议代理服务。在[系统代理模式](https://github.com/mozilla-firefox/firefox/blob/4be2d223d1d8242bf8e269df32b9edd3e2004577/netwerk/base/nsProtocolProxyService.cpp#L1035-L1042)下，该服务会获取[平台实现](https://github.com/mozilla-firefox/firefox/blob/4be2d223d1d8242bf8e269df32b9edd3e2004577/toolkit/system/osxproxy/components.conf#L5-L11)。macOS 实现同样用 `SCDynamicStoreCopyProxies` [读取设置并订阅通知](https://github.com/mozilla-firefox/firefox/blob/4be2d223d1d8242bf8e269df32b9edd3e2004577/toolkit/system/osxproxy/nsOSXSystemProxySettings.mm#L142-L174)，在[设置变更时刷新](https://github.com/mozilla-firefox/firefox/blob/4be2d223d1d8242bf8e269df32b9edd3e2004577/toolkit/system/osxproxy/nsOSXSystemProxySettings.mm#L220-L229)。
- **Zed** 的 Rust 客户端[启动时读取 `ProxySettings`](https://github.com/zed-industries/zed/blob/329ef4875474f3074993e546f7f64034836ef073/crates/zed/src/main.rs#L520-L525)。有显式代理时，它在 [`reqwest` 客户端中设置代理和 `NO_PROXY`](https://github.com/zed-industries/zed/blob/329ef4875474f3074993e546f7f64034836ef073/crates/reqwest_client/src/reqwest_client.rs#L83-L117)。这段路径只说明显式代理的处理方式，不能据此推断它完整支持 macOS 排除规则。

## Metheus 的选择

macOS 和 Windows 共用[同一条代理路径](../../crates/daemon-core/src/network/proxy.rs)。每次发送和重定向都按目标 URL 重新选路。系统手动代理配置及其排除规则交给 `proxy-watch`，环境变量和 `NO_PROXY` 继续沿用 `hyper-util` 的解析语义。后者[在 macOS 上只读取代理开关、主机和端口](https://docs.rs/hyper-util/0.1.21/src/hyper_util/client/proxy/matcher.rs.html#571-655)，单独使用会漏掉系统排除规则。

协议专用的环境变量优先于系统设置。系统设置读取失败时，请求报错。明确排除时直连。命中不可用的代理条目时，请求报错。没有适用的手动代理时才考虑 `ALL_PROXY`。连接池按直连、代理地址及认证信息隔离。

错误处理以 `proxy-watch` 返回的结果为界。它的 [macOS 配置解析器](https://docs.rs/crate/proxy-watch/0.4.0/source/src/sys/proxy_dict.rs)会跳过非数字类型的代理开关。此时应用可能看到未配置的协议，无法区分开关损坏与缺失。应用不再单独读取系统字典。

## 与 CFNetwork 的对照

`proxy-watch 0.4.0` 自行匹配 macOS 例外，[文档列出了与系统的差异](https://docs.rs/proxy-watch/0.4.0/proxy_watch/parse/index.html)。在本机一次配置快照中，14 个目标分别按 HTTP 和 HTTPS 判断，共 28 次，CFNetwork 与 `proxy-watch` 的手动代理路径都给出了 20 次直连和 8 次代理，逐项一致。目标包括简单主机名、IPv4、IPv6、域名和 `100.64.0.0/10` 边界。测试只对比选路，未发送请求，也未执行 PAC。

另用合成的 CFNetwork 配置，和从本机 macOS 规则克隆后替换单个 `HostPattern` 的 `proxy-watch` 匹配器做对照。此实验只比较规则匹配，不覆盖库读取合成系统配置的全过程。

| 排除项 | 目标 | CFNetwork | proxy-watch |
|---|---|---|---|
| `100.64.0.0/10` | `100.80.1.5` | 直连 | 直连 |
| `*.example.org` | `model.example.org` | 直连 | 直连 |
| `name.*` | `name.test` | 直连 | 直连 |
| `name.*` | `name` | 直连 | 代理 |
| `<local>` | `printer` | 代理 | 直连 |

这两类边界情况采用 `proxy-watch` 的匹配结果。Metheus 已删除对 [`CFNetworkCopyProxiesForURL`](https://developer.apple.com/documentation/cfnetwork/cfnetworkcopyproxiesforurl%28_%3A_%3A%29) 的手写绑定。[共享回归测试](../../crates/daemon-core/src/network/proxy/tests.rs)覆盖简单主机名、CIDR、按协议配置、认证隔离和代理失败。
