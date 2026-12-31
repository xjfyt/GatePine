# Traefik 的容器标签与网络选择

> **维护提示** — 改变发现来源、标签、选址规则或自动发布范围时复核
> **最后验证** — 2027-01-01，核对 Traefik v3 在线参考、Docker CLI 文档及 GatePine 管理契约。本文记录设计依据

## 一、借鉴的行为

[Traefik Docker 提供方](https://doc.traefik.io/traefik/reference/install-configuration/providers/docker/)可按标签筛选容器，选择网络并根据容器端口生成服务。其默认发现范围较宽，部署者可关闭默认暴露。[Docker 路由参考](https://doc.traefik.io/traefik/reference/routing-configuration/other-providers/docker/)提醒运维人员把秘密保存在独立的凭据载体中。对多网络、多端口的主机，自动选择可能使网关访问不到容器。GatePine 要解决的具体问题是让操作者在切换前看清会暴露哪个域名、哪个监听器会把请求发往哪些节点。

## 二、适配单机 GatePine

[容器标签](https://docs.docker.com/engine/manage-resources/labels/)仅声明是否参与、域名、应用端口和分组。监听器和 Docker 网络由主机管理员指定。[Docker inspect 的投影](https://docs.docker.com/reference/cli/docker/inspect/)限制进入发现工具的数据。一次性预览命令结束即退出。选择自动同步时由操作者独立运行主机进程。两种方式下网关均不读取 Docker 接口。

首次建站只生成 GatePine 草案，遇到同名服务、同名路由或会被新域名覆盖的已有路由就停止。后续更新只改白名单指定的 HTTP 服务节点。管理端仍按完整配置与版本预览、发布和回滚，杜绝自动创建公网入口。默认仅预览，复核后显式提交。若要[自动同步](../../09-archive/specs/2027-01-01-discovery.md)，需先确认当前无差异、批准服务和子网范围，再启动同步。只有连续两轮发现结果一致才尝试发布。来源离线保留原版，人工发布或出现无法核对的提交结果时停止。

## 三、验证与局限

参见[容器发现手册](../../05-maintenance/06-discovery.md)与 `tests/test_discovery.py`、`tests/test_discover_watch.py`。核对选择指定网络、同组扩缩容、敏感信息不进入报告、冲突不写入、缺少来源时不清空、版本变化后失效、发布断线不重发。离线样本和替身命令只能核对转换与发布契约，Docker CLI 版本、网络可达性、证书和实际应用健康仍需在目标环境演练。
