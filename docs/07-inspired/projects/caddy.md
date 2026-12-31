# Caddy 静态挂载与并发变更

> **维护提示** — 页面回退条件、资源路由或发布并发协议变化时复核
> **最后验证** — 2026-12-31

## 一、参考行为

[Caddy 2 的 SPA 示例](https://caddyserver.com/docs/caddyfile/patterns)将后端 API 和前端页面分开处理。其[配置 API](https://caddyserver.com/docs/api)通过 ETag 与 If-Match 防止并发写入覆盖已有修改。

## 二、实现与差异

2026-12-31 核对 `src/files.rs`、`src/history.rs` 和 `src/runtime.rs`。GatePine 为资源目录单独生成禁用 SPA 回退的静态路由。普通页面导航可按条件回到首页，丢失的脚本和接口错误则保留原有响应语义。配置发布通过请求正文中的 `baseRevision` 校验基础版本。

验证时使用两个独立会话基于同一版本修改配置。首个发布成功后，第二个会话再次提交旧版本应得到冲突，检查差异后再应用更改。

## 三、可信前置代理与下载等待

从[可信代理的逐跳解析](https://caddyserver.com/docs/caddyfile/options#trusted-proxies-strict)和[回源传输选项](https://caddyserver.com/docs/caddyfile/directives/reverse_proxy)提炼两个独立问题。入口侧需要知道谁有权声明客户端地址，回源侧需要分清上游暂时无数据和客户端暂时不读。

GatePine 在每个快照中编译 HTTP 监听器的可信网段。仅对可信直连对端要求有效的 `X-Forwarded-For`，从右向左选取来源。TCP、UDP 和管理面保持各自的规则。回源侧只在请求下一帧却没有取得数据时启动可选计时器。并发名额随响应流或 WebSocket 桥接释放。

`tests/test_trusted_proxies.py` 使用两层代理和复用连接核对热更新及回退。`tests/test_upstream_limits.py` 分别验证上游停顿与客户端背压。协议范围见[数据面说明](../../04-modules/01-data-plane.md)。
