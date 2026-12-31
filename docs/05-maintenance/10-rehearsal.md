# 单站迁移与原路回切演练

> **对应代码**
> - `scripts/migrate.py` — 离线转换与跳过项
> - `scripts/migration-rehearsal.py` — 合成站点、发布与回切检查
> - `scripts/migration-compare.py`、`tests/test_migration_compare.py` — 独立 Nginx 与迁移后站点对照
> - `tests/test_migration_rehearsal.py` — 拒绝条件、隔离检查和真实回环演练
>
> **维护提示** — 源模型、路由转换、证书绑定、预检、发布结果、连接统计变化时核对
> **最后验证** — 2027-01-01，第四、五节保留旧版基线。macOS ARM64 与 Linux x86_64 回环复验 `requestAuthority` 和按站回切。真实 Nginx 同端口对照只在 Linux 执行。已复测缺尾斜杠跳转和两次带流回切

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

门户的三条反代规则在 `automatic` 中均列出 `hostHeader.mode=requestAuthority` 与 `preserveHost=false`。演练原版站点沿用 `preserveHost=true`。切换门户后另查无端口、显式默认端口、大小写与末尾点的原始 Host。该组请求独立于第五节的固定样本。订单站点沿用默认节点 Host。

门户保留显式的 `location = /api`，该请求仍应回源。另设 `location /catalog/`，让转换器为 `/catalog` 补一条精确 301。`automatic` 应含 `redirect=/catalog/` 和 `redirectKeepQuery=true`。切换后分别从 HTTP 和 HTTPS 检查完整站内地址、重复查询、空值、加号、编码、裸问号和空正文，确认跳转期间两个上游均未收到请求。单独访问 `/catalog/` 应只回源一次，回切后 `/catalog` 恢复 404。

Nginx 在线文档中，[带 URI 的代理](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_pass)与[以斜杠结尾的位置](https://nginx.org/en/docs/http/ngx_http_core_module.html#location)涉及规范化路径替换和缺斜杠时的跳转。Higress Console 主分支的[路由字段](https://github.com/higress-group/higress-console/blob/main/frontend/src/interfaces/route.ts)和[服务源字段](https://github.com/higress-group/higress-console/blob/main/frontend/src/interfaces/service-source.ts)只覆盖部分设置。按 [Higress 最新版插件说明](https://higress.cn/docs/latest/user/plugins/intro/)分别复核路由级、域名级、全局策略，尤其是认证与调用方范围。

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

## 五、与独立 Nginx 对照同一站点

在隔离环境准备 Python 3.9 以上版本、GatePine 和系统 Nginx。建议使用无外网的普通用户容器、可写的临时目录和只读的程序挂载。Nginx 需支持 `-e stderr` 以及常用 HTTP、代理和临时路径指令。临时目录使用仅含字母、数字、点、下划线、短横线和斜杠的绝对路径。

```bash
python3 -B scripts/migration-compare.py --binary target/release/gatepine --nginx /usr/sbin/nginx
GATEPINE_TEST_BINARY="$PWD/target/release/gatepine" GATEPINE_TEST_NGINX=/usr/sbin/nginx \
  python3 -B -m unittest discover -s tests -p 'test_migration_compare.py'
```

脚本只使用内置 HTTP 样本。它给独立 Nginx 和离线转换器同一份 `server` 片段，在同一回环高端口先访问 Nginx，待该子进程退出后由临时 GatePine 预览、发布并接收相同请求。两个实例共用合成的静态资源和回环上游。脚本不会跟随重定向，不修改宿主服务。它不接受站点配置文件、管理地址或业务上游参数。省略 `--nginx` 时从当前搜索路径解析 `nginx`。

每条记录核对状态、完整的 `Location`、业务正文以及回源次数。回源时再核对方法、Host 和含查询串的原始请求目标。对 Nginx 的默认 HTML 状态页只核对页面类别和状态，忽略版本尾注。所有差异都限定到具体样本。重点复核下表。

| 请求 | 关注点 |
|---|---|
| `/api` 和 `/api/` | 缺斜杠时两端均应返回 301 且不回源。Nginx 返回绝对地址和默认 HTML，GatePine 返回 `/api/` 和空正文。带斜杠的请求应各回源一次 |
| `/apix` 和 `/v1x` | 区分 `location /api/`、普通字符串前缀 `location /v1` 与完整路径段的匹配边界 |
| `/api/list`、`/api/missing` | 普通与重复查询、百分号编码、上游 404 原文和实际命中次数 |
| `/host`、`/api/list` 和 `/api/default-port` | 对照 `$host` 与 `$http_host`。最后一项请求发送到临时高端口，Host 中写入 `:80`，要求两端保留它并各回源一次 |
| `/fixed`、`/direct` 和未知域名 | 核对固定原文与默认上游 Host。另查单站 Nginx 的默认站点是否等同于显式域名路由 |
| `/legacy`、`/docs`、`/docs/` 及脚本文件 | 核对固定和目录跳转、绝对与相对目标、查询参数，以及不同目录实际返回的资源 |

查看 JSON 的 `knownDifferences`、`unexpectedCases` 和每项的 `reason`。`differences` 逐项列出两端实际不同的 `status`、`body`、`location`、`upstream`。`unexpected` 单独列出偏离各自登记值的字段，即使两端同时退化也会报错。每端的 `LocationForm`、`BodyKind` 和 `OriginCalls` 分别给出地址形式、正文类别和回源次数，字段以 `nginx` 或 `gatepine` 开头。分类只用于说明，完整地址、业务正文和每次回源仍按原规则逐条核对。

退出码 0 表示两端符合逐条登记的结果。即使为 0，也应单独检查 `equivalent`，它在存在已知差异时为 `false`。加 `--require-equivalent` 后，已知差异也令命令退出 1。任一侧结果偏离登记值、出现跳过项或进程启动失败时返回 1，参数错误返回 2。合成样本未涵盖实际业务配置、登录、TLS、跨域和缓存策略。生产切换仍需按第三节逐站核对。

引入服务级 Host 选择前，Linux x86_64 使用 Nginx 1.30.9 和 GatePine 发布构建（SHA-256 前缀 `207462771abb`）在断网容器的回环接口核对 16 条请求。9 条结果一致，7 条已登记差异，未出现其他差异。差异涉及 `/api` 自动跳转、`/apix` 默认错误页正文、`/host` 回源端口、`/v1x` 匹配、`/legacy` 和 `/docs` 跳转、未知域名的首页。严格等价检查按预期返回 1，不能直接据此切换同类业务。

初次运行真实二进制时，测试将临时端口与单测固定端口比较，导致结果断言失败。改为先校验域名和高端口范围，再核对所有相关请求使用同一端口。复测全套 6 项均通过。

**旧版 21 条基线。** 加入四种主机选择后，在相同版本 Nginx 和 GatePine 发布构建（SHA-256 前缀 `9d2f746cabdc`）上回放 21 条。14 条一致，7 条已登记差异，未出现其他差异。非默认端口、大小写、尾点和固定主机样本均符合预期。原来的 `/host` 差异消失，新增一项显式 `:80` 差异。缺尾斜杠的代理请求、默认 404 正文、路径段匹配、固定跳转正文、静态目录跳转和未知域名仍有差异。严格模式退出 1，普通模式和 7 项对照测试通过。

**显式默认端口复测。** Linux x86_64 的 Nginx 1.30.9 与 GatePine 发布构建（SHA-256 前缀 `415db514b6f7`）回放 21 条。15 条一致，6 条已登记差异，未出现其他差异，`equivalent=false`。保留原 21 条请求的域名、路径、顺序与核验项。`/api/default-port` 现在要求 GatePine 与 Nginx 的回源 Host 及业务回显完全一致。任何一端省略 `:80` 都按意外差异处理。其余已登记差异仍逐项核对。实站验收应按新旧规则逐条判断，不用匹配项比例代替回放。

同批脚本在 macOS ARM64 和 Linux x86_64 各完成两次回切。门户从版本 1 到 2 再恢复为 3，订单从 3 到 4 再恢复为 5。每次保持两条 SSE，过期版本的回滚均被拒绝。这两次检查使用生成的站点、上游和临时身份，未接入现有服务。

**缺尾斜杠跳转复测。** Linux x86_64 上的 Nginx 1.30.9 与 GatePine 发布构建（SHA-256 前缀 `da95d9403521`）用新草案回放同一批 21 条请求。15 条一致，6 条有已登记差异，未出现其他差异，`equivalent=false`。精确路由使 `/api` 在两端都返回 301，回源次数都为 0，差异缩小到默认正文和 `Location` 形式。Nginx 返回绝对地址，GatePine 返回站内路径。其余五项是前缀边界、固定跳转正文、目录跳转和首页行为。站点回切在 macOS ARM64 和 Linux x86_64 各完成两次，每次保持两条 SSE。实站验收时仍需逐条核对新旧规则和客户端跳转行为。
