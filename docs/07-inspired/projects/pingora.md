# Pingora 执行资源划分

> **维护提示** — 调整 HTTP 引擎、监听器归属或执行器数量时复核
> **最后验证** — 2026-12-31

## 一、参考行为

[Pingora 0.9.1 运行时文档](https://github.com/cloudflare/pingora/blob/0.9.1/docs/user_guide/internals.md)说明每个框架 Service 拥有自己的线程池或 Tokio 运行时，一个 Service 可以监听多个入口。若把业务上游逐个映射成框架 Service，执行资源也会随之增长。

## 二、实现与差异

2026-12-31 核对 `Cargo.toml`、`src/runtime.rs` 和 `src/web.rs`。GatePine 的服务表示可复用的上游资源。HTTP 使用 Hyper，管理和监听由主事件循环负责，普通 TCP 和 HTTP 连接在所有站点共用的一组固定工作线程上处理。发布前尝试准备新增套接字，地址和协议均未变化的入口可以复用。

该选择增加了自行处理升级连接、背压和连接排空的工作量。验收应在不同站点数量下分别观察线程、活跃连接、内存、配置切换时间和长流行为。尚无同环境双引擎对比结果可用于判断哪套引擎更快。
