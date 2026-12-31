# NGINX 路径语义

> **维护提示** — 路由前缀、路径规范化或转发地址发生变化时复核
> **最后验证** — 2026-12-31

## 一、参考行为

[NGINX 当前 HTTP 代理文档](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_pass)区分带 URI 和不带 URI 的 `proxy_pass`。回源路径取决于匹配位置、重写方式和目标中的路径。迁移时只检查上游主机容易漏掉路径差异。

## 二、实现与差异

2026-12-31 核对 `src/routing.rs` 与 `src/web.rs`。GatePine 明确设置 `pathPrefix` 和 `stripPrefix`。前缀 `/api` 可以匹配 `/api` 和 `/api/items`，不会匹配 `/apix`。启用去前缀后，`/api/items?p=2` 应转给上游的 `/items?p=2`。

迁移检查应同时覆盖前缀自身、子路径、相似前缀和带查询串的请求。复杂正则、变量和多次重写需要逐条核对最终结果。
