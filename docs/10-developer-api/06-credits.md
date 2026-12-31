# 本机 HTTP 调用点数示例

> **对应代码**
> - `plugins/examples/src/bin/gatepine-credits.rs` — 规则、预留、结算和超时释放
> - `plugins/examples/src/bin/credits/inspect.rs` — 本机只读对账、状态计数和按请求核对
> - `plugins/examples/src/bin/credits/tests.rs` — 并发、重启、边界和去重回归
> - `plugins/examples/tests/inspect.rs` — 独立命令、错误输出和只读行为回归
> - `scripts/credits-smoke.py` — 真实网关、隔离插件及回环上游验收
>
> **维护提示** — 调整插件协议、成功条件、规则版本、账本格式、记录上限或超时时复核
> **最后验证** — 2027-01-01，macOS ARM64 离线通过 10 项积分单测、3 项独立查看命令测试和示例包严格 Clippy。macOS ARM64 与 Linux x86_64 回环核对 SSE 期间重启、取消、预留回收、迟到成功及相应的只读查询

## 一、适用边界

`gatepine-credits` 是可选的独立 Rust 进程。每份账本服务一个内置调用方。规则 `http-2xx-v1` 在授权时预留 1 个示例点数，收到网关记录的 HTTP 2xx 终态才使用该点。只用于本机演练，**不涉及法币、真实扣款或商业接口**。

仅绑定能够用 HTTP 终态判定成功的普通业务路由。v1 完成事件没有 gRPC 业务状态、WebSocket 隧道结果、客户端收妥证明或完整的上游账单，也无法仅凭授权事件识别这些协议。请勿用于此类业务。长响应必须在预留有效期内结束并送达回报。用量和字节不参与点数计算。只需采集用量时可选[计量示例](./04-plugins.md)。

## 二、启动隔离示例

在 Unix 环境从仓库根目录构建。命令创建短路径的专用临时目录，保持插件与网关运行用户相同。SQLite 以拒绝符号链接的方式打开账本，先用物理路径解析 macOS 的临时目录别名。初始化只接受全新的数据库文件，启动时只打开已有账本。重启请沿用原绝对路径，避免误建另一笔额度。

```bash
cargo build --locked --manifest-path plugins/Cargo.toml --bin gatepine-credits
base=$(mktemp -d /tmp/gp-credits.XXXXXXXX)
base=$(cd "$base" && pwd -P)
mkdir -m 700 "$base/run" "$base/state"
export GATEPINE_PLUGIN_DIR="$base/run"
credits="$PWD/plugins/target/debug/gatepine-credits"
ledger="$base/state/credits.sqlite"
"$credits" init "$ledger" keys team 100 900
"$credits" "$base/run/credits-v1.sock" "$ledger" &
plugin_pid=$!
```

`init` 最后四个参数依次为内置调用方策略 ID、调用方 ID、初始点数 1 至 4096 和预留秒数 1 至 86400。示例支持 1 至 128 字节的英文字母、数字、点号、下划线和短横线组成的 ID。调用方身份、点数、有效期和规则在本账本中固定，不随网关配置版本重置。勿把曾停用的策略和调用方标识重新分给其他主体。

在上述环境中另向隔离网关注入随机测试值 `GATEPINE_KEY_TEAM`，再启动网关。将下列两条策略加入草案，在普通 HTTP 路由的 `policyIds` 中按 `["keys","points"]` 引用。按需启用路由的 `requestId` 以便与最近的账本记录核对。预览、发布、权限和停用步骤见[本机插件手册](./04-plugins.md)。

```json
[
  {"id":"keys","consumers":[{"id":"team","keyEnvs":["GATEPINE_KEY_TEAM"]}]},
  {"id":"points","plugin":{"id":"credits-v1","report":true,"credential":"none","timeoutMs":1000}}
]
```

只传认证后的调用方标识。缺少 `report`、试图传入 Bearer 或数据库不可用时不放行，网关返回 503。调用方不符返回 403。额度已占满时返回 429。内置认证不通过的请求在进入插件前就会被拦截。

## 三、按请求核对状态

网关生成请求 ID。每次有效授权和完成回报都在独立的 [SQLite 写事务](https://www.sqlite.org/lang_transaction.html)内执行，提交后才返回。可用点数等于初始点数减去所有 `held` 与 `spent`。不另设一份需要反复增减的余额。

| 状态 | 何时进入 | 重复或迟到时的处理 |
|---|---|---|
| `held` | 额度允许，固定原始预留截止时间 | 同 ID 和相同授权元数据可重取放行结果，不续期也不再占点 |
| `spent` | 截止前收到匹配的 2xx 完成回报 | 完全相同的回报继续确认，禁止用同一 ID 再次授权 |
| `released` | 截止前收到其他 HTTP 终态，含 499 取消 | 释放预留，不能用后续 2xx 改写 |
| `expired` | 到达截止毫秒仍未收到可用回报，或检测到主机时钟回拨 | 释放预留，允许记录首次匹配的迟到回报，状态仍为过期 |
| `limited` | 当时没有可用点数 | 即使之后有其他预留释放，同 ID 仍返回 429 |

请求 ID 相同但策略、路由、调用方、版本或授权方法不一致，或者重复终态的状态码、字节、用量信息不一致时拒绝冲突。未知 ID 以及 `limited` 对应的完成回报不确认，不产生新记录。客户端重新发起 HTTP 请求会得到新 ID，网关内部重试沿用原 ID。此机制只对网关请求去重，业务订单的去重仍由应用负责。

启动、每次请求与约每秒一次的回收任务都会检查过期预留。以账本处理时的主机 UTC 毫秒为准，恰好到期算过期。检测到当前时间早于库内最后记录的时间时，已有预留全部释放为 `expired`，新授权返回 503 直至时钟追平。时钟前跳可能提前释放。两次检查之间未观测到的时间跳变无法还原。数据库锁忙、磁盘阻塞或进程停止时回收可能延后，下一次成功事务重新核对。网关内存报告队列遇到进程崩溃可能丢失，也可能在插件处理后丢失确认。缺少回报会造成已成功的请求未使用点数，请另行对账。

```bash
sqlite3 -readonly "$ledger" \
  "SELECT quota - (SELECT count(*) FROM calls WHERE state IN ('held','spent')) AS available FROM account;"
sqlite3 -readonly "$ledger" \
  'SELECT request_id, route, revision, state, deadline_ms, status FROM calls ORDER BY rowid DESC LIMIT 10;'
```

## 四、本机只读对账

在能读取该示例账本的本机终端执行。沿用第二节的绝对路径，父目录权限为 `0700`。第一条查看整本统计。第二条把示例 UUID 换成测试请求的 `X-Request-ID`，同时核对这一条请求。无需启动网关或插件，也不会连接套接字。

```bash
"$credits" inspect "$ledger"
"$credits" inspect "$ledger" 00000000-0000-4000-8000-000000000001
```

命令从同一个 SQLite 只读事务取数，支持最多 4096 条记录。发现第 4097 条时拒绝返回部分统计。既不补写回报，也不触发预留回收。插件在线时状态仍可能随时变化。只在需要时查看，连续读取可能与写事务争用锁。输出反映这个示例账本中**已经提交的点数状态，不能代替财务结算**。

成功退出 0，标准输出为一行 JSON。默认不列出请求。两种用法都不输出路径、账户、请求 ID、凭据、业务内容或用量数值。时间均为 UTC Unix 毫秒。

| 字段 | 核对方式 |
|---|---|
| `version`、`rule`、`checkedAtMs` | 查看格式版本 1、点数规则 `http-2xx-v1` 和取样时刻。版本仅指本机命令输出 |
| `quota`、`available` | 初始点数与账面可用点数。后者扣除了全部 `held` 和 `spent`，包括尚未回收的超时预留 |
| `records`、`recordLimit`、`states` | 已占记录数、容量 4096 和第三节五种状态的计数。记录满后即使有可用点数也无法接纳新 ID |
| `heldPastDeadline`、`nextDeadlineMs` | 已到期仍记为预留的条数，以及全部预留中最早的截止时间。没有预留时为 `null` |
| `clockBehind` | 取样时钟早于账本最后记录的时间。此时先核对主机时钟。读命令不会代替插件处理回拨 |
| `expiredWithoutReport`、`expiredWithReport`、`expired2xx` | 已过期但尚无回报、已过期且收到回报、其中收到 2xx 的条数。即使收到 2xx 也未扣点。时钟回拨也可能导致提前过期 |
| `reports`、`reported499`、`reportsMissingUsage` | 已记录回报的请求数，其中状态为 499 和缺少用量的条数。重复回报只计一次。后两项可重叠，显式零用量不算缺失 |
| `request` | 只在指定 UUID 后出现。查无记录时仅返回 `found=false`。命中时返回 `found=true`、`state`、十进制字符串 `revision`、`startedAtMs`、`deadlineMs`、`reportedAtMs`、`status` 和 `usagePresent`。无回报时后三项为 `null`，有回报但未带用量时 `usagePresent=false` |

**长响应与重启。** 先记下模拟长流的请求 ID 和发布版本。请求未结束时通常为 `held`。中途重启插件后继续使用原账本，原截止时间不变。截止前收到 499 会释放预留。先过期再收到 499 或 2xx 时仍为 `expired`。499 也可能是业务响应，不能仅凭状态码认定具体取消原因。v1 没有 SSE 事件完整性或供应商实际扣费信息。

若插件已停止，`heldPastDeadline` 增长不会自动改变账面余额。检查原账本、时钟和锁，恢复原实例后再次读取。持续缺少回报时同时核对[插件报告队列](./04-plugins.md)，不要根据缺失回报推算零用量，也不要重放业务请求来补记录。查无 ID 仅说明本账本未记录，仍需核对原来的插件与授权结果。

参数无效、账本不存在、不可读、非本示例数据库、记录不符或锁等待失败时非零退出，标准输出为空。示例采用 SQLite 回滚日志，查看命令在打开数据库前先检查文件头，拒绝 WAL 格式，以免在目录内创建辅助文件。确认使用真实目录的绝对路径，排查权限、规则版本和占用后重试。出现异常时保留原库及日志，避免重新初始化。

## 五、容量、升级和停止

每个账本最多保留 **4096 个不同请求 ID**，包括额度不足的申请。没有滚动清理或自动重置。满后新 ID 返回 503，已记录的预留仍能结算、释放和去重。主库另设 [SQLite 页数上限](https://www.sqlite.org/pragma.html#pragma_max_page_count)，最多 16 MiB。回滚日志、临时文件和备份需另留空间。发生数据库异常时排查目录权限、锁、磁盘和规则版本，保留原库及回滚日志，不删除或自动初始化。

停止前先停用测试入口，等正在运行的请求、插件报告和预留处理完毕，再执行以下命令。异常退出遗留的套接字按[插件手册](./04-plugins.md)处理。恢复时使用同一账本。升级到不兼容规则或需要新一轮演练时，先封存旧账本，再用新的套接字 ID 和不同数据库明确开始新一轮。删除旧记录、回退到旧备份或换新数据库都会失去原去重历史，不得拿新账本接收旧流量。

```bash
kill -TERM "$plugin_pid"
wait "$plugin_pid"
```

## 六、复现验证

在仓库根目录执行。脚本仅访问临时 Unix 域套接字、本机 HTTP 上游和独立测试目录，不需要真实业务密钥。回环上游发送首个 SSE 事件后暂停。第一轮切换配置、强制停止插件、核对离线预留，再重启插件并取消请求，检查原版本的 499 与释放。第二轮等预留到期才发送末个事件，核对收到 2xx 后仍保持过期。短时演练验证状态转换，不衡量长时并发流的内存占用。

```bash
cargo build --locked --bin gatepine
cargo build --locked --manifest-path plugins/Cargo.toml --bin gatepine-credits
cargo test --locked --manifest-path plugins/Cargo.toml --bin gatepine-credits
cargo test --locked --manifest-path plugins/Cargo.toml --test inspect
python3 -B scripts/credits-smoke.py --binary target/debug/gatepine --plugin-dir plugins/target/debug
```
