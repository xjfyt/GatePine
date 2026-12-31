# 单站迁移与原路回切演练

> **对应代码**
> - `scripts/migrate.py` — 离线转换与跳过项
> - `scripts/migration-rehearsal.py` — 合成站点、发布与回切检查
> - `tests/test_migration_rehearsal.py` — 拒绝条件、隔离检查和真实回环演练
>
> **维护提示** — 源模型、路由转换、证书绑定、预检、发布结果、连接统计变化时核对
> **最后验证** — 2027-01-01，macOS arm64 本地构建，实测范围见第四节

## 一、先划分站点边界

离线生成的草案可能只含站点的一部分。**同一入口和域名下有任何跳过项时，先阻止整个站点切换。** 例如带认证的子路由被跳过，保留的根路由可能会接走子路径。共享服务、通配域名或默认站点也要沿引用关系一起排查。实际输入请按[迁移说明](./02-migration.md)离线复核。

本演练只处理手写的虚构样本。执行以下命令预览各站点的 `automatic` 可转换规则、`manual` 人工核对项、`refused` 跳过原因以及 `eligible` 是否可在补齐样本配置后进入回环演练。预览使用占位高端口，不启动进程、不联网。

```bash
python3 -B scripts/migration-rehearsal.py --plan-only
```

| 样本站点 | 转换来源 | 演练处理 |
|---|---|---|
| `portal.example.test` | Nginx 精确位置和带 URI 的反代、固定跳转、静态挂载 | 人工准备资源文件、HTTPS 和跨域策略，核对 Host、路径替换、目录跳转、资源及状态码 |
| `orders.example.test` | Higress 静态服务源、按请求方法选择的前缀重写与跳转 | HTTP 入口，检查实际回源端口、Host 和人工补齐的跨域策略。另一个站点的 TLS 服务继续可用 |
| `tls.example.test` | Nginx 源站包含 SSL 入口 | 整站拒绝。需单独迁移证书与监听器，禁止自动降级 |
| `locked.example.test` | Higress 根路由和带认证的子路由 | 报告保留可转换部分，整站拒绝，禁止把根路由单独发布 |

Nginx 在线文档中，[带 URI 的代理](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_pass)与[以斜杠结尾的位置](https://nginx.org/en/docs/http/ngx_http_core_module.html#location)涉及规范化路径替换和缺斜杠时的跳转。样本给前缀自身另配精确位置，单独断言两条路径。Higress Console 主分支的[路由字段](https://github.com/higress-group/higress-console/blob/main/frontend/src/interfaces/route.ts)和[服务源字段](https://github.com/higress-group/higress-console/blob/main/frontend/src/interfaces/service-source.ts)只覆盖部分设置。按 [Higress 最新版插件说明](https://higress.cn/docs/latest/user/plugins/intro/)分别复核路由级、域名级、全局策略，尤其是认证与调用方范围。

## 二、在隔离副本上发布和回切

在仓库根目录准备 Python 3.9 或更高版本、可用的 `openssl` 和本地 GatePine 二进制。脚本不接受站点文件、管理地址或真实凭据。用新建的临时数据目录、随机管理口令、临时测试 CA 和叶证书启动一个副本。所有监听和上游仅使用 `127.0.0.1` 的临时高端口。脚本不执行 Nginx 或 Higress，不变更系统信任库、DNS 或现有实例。

```bash
python3 -B scripts/migration-rehearsal.py --binary target/debug/gatepine
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" python3 -B -m unittest discover -s tests -p 'test_migrat*.py'
```

1. 在同一个 HTTP 入口发布两个站点的基线，并为门户绑定校验域名的 HTTPS 入口。分别向 A 上游与网关请求，对比 Host、请求方法、目标路径和重复查询参数。
2. 每次只把一个域名改到 B。先预览并复核生效版本，保留基线 SSE 的第一段，再发布候选。核对新请求、受信和未授权来源的跨域预检、上游 404、相似路径、跳转等。同时确认另一个域名没有切换。
3. 保留候选 SSE 的第一段。先验证使用过期版本回切会收到 409，候选继续服务。再用[管理接口](../10-developer-api/01-management-api.md)按当前版本回滚到本轮基线，确认生成新版本、配置与基线一致，新请求重新命中 A。最后分别放行两个旧流，逐个检查尾段和结束状态，等活动请求和客户端连接都归零。
4. 报告 `runs` 按站点列出基线、候选和恢复后的版本。使用单调时钟从发出回滚请求前计时，`rollbackMs` 截至管理响应解析完毕，`restoredMs` 截至新连接首个正确业务响应读完。两者都不包括旧流排空、公共 DNS 生效或宿主端口切换。查看 `heldStreams`、`remainingRequests`、`remainingConnections`，勿把空闲上游连接池计为残留客户端。

成功返回 0，两个预期拒绝样本必须仍被拒绝。回环请求、拒绝断言、证书生成或清理失败返回 1，参数错误返回 2。先检查对应步骤、可执行文件、临时目录和端口可用性，再从新的临时目录完整重跑。输出只描述内置样本和本次检查，不含凭据与配置正文。

## 三、切换真实站点前的复核

演练中的 A、B 都是测试上游。直接回源对照只验证手写预期，未验证真实 Nginx 或 Higress 实例的全部行为。实际迁移另行保留原入口和已验证版本，逐站核对以下内容。

| 时机 | 需记录或核对 |
|---|---|
| 变更前 | 监听地址与宿主端口、SNI 域名与证书链、域名及默认站点、重写和插件继承、匿名与已授权的预期结果、静态目录和资源版本 |
| 预演 | 在获准的测试环境向原入口与候选重放相同的脱敏只读请求。比较状态、Location、预检、文件摘要、查询参数与真实回源 Host。标出允许差异及其负责人 |
| 切换中 | 每次只改核准的入口。同步看另一个域名、长流、错误率和新旧目标。任一关键结果偏离预期即停止后续迁移 |
| 回切后 | 恢复原入口或使用已验证的历史版本。另行恢复已变更的证书文件、静态目录、DNS 和端口映射。记录首次业务恢复时间与旧流排空时间，确认无遗留监听或流量后再下线副本 |

## 四、已验证范围

2027-01-01 在 macOS arm64 上，以同一份本地 release 构建、LibreSSL 3.3.6、Python 3.9.6 与 3.12.13 分别运行 `test_migrat*.py`，两轮各 40 项通过。另以 Python 3.12.13 顺序启动 10 个独立副本，每次演练门户再演练订单，单次回切同时保留 2 条 SSE，无额外业务负载。下表是每个站点 10 次观察的中位数与最小到最大值，单位毫秒，供复跑时核对计时范围。

| 站点 | 管理端返回 | 新连接首个正确响应 |
|---|---|---|
| 门户 | 0.647（0.533 至 2.438） | 0.941（0.745 至 2.744） |
| 订单 | 0.806（0.657 至 2.173） | 1.075（0.932 至 2.671） |

20 次过期回切均被拒绝，按当前版本恢复后，20 次演练的活动请求和客户端连接均归零。结果仅反映该环境的空载回环行为。生产证书、真实账号、公共网络和负载均衡器切换均不在脚本范围内。
