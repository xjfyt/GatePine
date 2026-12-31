# NGINX 路径语义

> **维护提示** — 路由前缀、路径规范化、转发地址或停机信号发生变化时复核
> **最后验证** — 2027-01-01

## 一、参考行为

[NGINX 当前 HTTP 代理文档](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_pass)区分带 URI 和不带 URI 的 `proxy_pass`。回源路径取决于匹配位置、重写方式和目标中的路径。迁移时只检查上游主机容易漏掉路径差异。

## 二、实现与差异

2026-12-31 核对 `src/routing.rs` 与 `src/web.rs`。GatePine 明确设置 `pathPrefix` 和 `stripPrefix`。前缀 `/api` 可以匹配 `/api` 和 `/api/items`，不会匹配 `/apix`。启用去前缀后，`/api/items?p=2` 应转给上游的 `/items?p=2`。

迁移检查应同时覆盖前缀自身、子路径、相似前缀和带查询串的请求。复杂正则、变量和多次重写需要逐条核对最终结果。

## 三、精确位置迁移

按 [NGINX 的 location 匹配规则](https://nginx.org/en/docs/http/ngx_http_core_module.html#location)复核独立的 `location = /ready`。GatePine 匹配规范化后的路径，显式设置 `exactPath`，仍沿用自身的域名、方法和查询条件。迁移工具对可能触发内部跳转的静态规则和语义不明确的尾斜杠保留人工复核，见[迁移说明](../../05-maintenance/02-migration.md)。

## 四、关闭监听器和排空已有会话

[NGINX 信号约定](https://nginx.org/en/docs/control.html)区分快速退出、平滑退出和重新加载。`worker_shutdown_timeout` 可以为[老工作进程的退出](https://nginx.org/en/docs/ngx_core_module.html#worker_shutdown_timeout)限制等待时间。对单机数据库、SSH 转发而言，停机时应尽快释放监听器，同时给已连接的客户端保留可预测的收尾机会。

GatePine 由一个进程内的工作线程共享配置快照。热发布继续保持已有的透传连接。在 SIGTERM 或 Ctrl+C 停止整个进程时，按[启动选项](../../05-maintenance/01-operations.md)设置同一个单调时钟截止时刻。复用已有的 10 秒业务连接等待上限，默认仍立即中断。保持已经在运行的双向读写任务，不重新发起回源、重读前缀或清空缓冲。核对两个工作线程、半关闭、TLS 预读、到期关闭、提前完成以及同端口重连。
