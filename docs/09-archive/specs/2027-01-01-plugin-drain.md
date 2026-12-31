# 本机插件分组与换版排空

> **状态** — CURRENT，[XR-04](../plans/2026-12-31-next-stage.md) 实施约定
> **对应代码**
> - `src/plugins.rs`、`src/plugins/reports.rs` — 授权、报告预留与终态
> - `src/runtime.rs`、`src/plugins/observations.rs` — 换版时的授权顺序、有界样本与按 ID 汇总
> - `src/plugins/tests/publication.rs` — 迟到授权、回滚、启动恢复和提交失败用例
> - `src/admin.rs` — 受限的按需查询
>
> **维护提示** — 改动插件容量、回报重试、权限或控制台换版提示时复核
> **最后验证** — 2027-01-01，macOS ARM64 通过严格 Clippy 和 471 项 Rust 自动测试，2 项手工基准另测。macOS ARM64 与 Linux x86_64 回环通过 8 项插件换版检查，覆盖撤下、重新添加同名插件、迟到授权、原绑定报告重试与 SSE 取消。实流和性能验收见[工程进度](../../../PROGRESS.md)

## 一、查询契约

`GET /admin/v1/metrics/plugins` 要求 `metrics:read`。无参数，请求成功返回 200。沿用管理端的 401 和 403。只读取内存，不枚举文件、不连接插件、不调用授权或写入报告。旧版 `/metrics` 总数和 Prometheus 保持不变。

```json
{
  "enabled": true,
  "revision": 12,
  "capacity": 512,
  "evictions": 0,
  "rows": [
    {
      "id": "meter-v1",
      "configured": false,
      "sampled": true,
      "inFlight": 0,
      "allowed": 3,
      "denied": 0,
      "unavailable": 0,
      "busy": 0,
      "reportPending": 1,
      "reportAcknowledged": 2,
      "reportFailed": 0,
      "reportRetries": 0,
      "lastAuthorization": "allowed",
      "lastAuthorizationAt": "2027-01-01T01:20:00.000Z",
      "lastReport": "acknowledged",
      "lastReportAt": "2027-01-01T01:19:59.000Z"
    }
  ]
}
```

1. 所有字段必有。未启用时 `enabled=false`、`rows=[]`、`evictions=0`，仍返回当前配置版本和固定样本容量。已启用但无配置或样本时也可为空。
2. `revision` 为读到的快照版本。`rows` 合并生效快照所有策略引用的插件 ID 与进程内保留的样本，区分大小写、去重、按 ASCII 升序，最多 4096 + 512 行。`configured` 表示至少一条生效配置中的策略引用该 ID，未绑定路由的策略也计入。若恢复失败，快照可保留尚未通过校验的配置。对于 `/metrics` 中 `ready=false` 的版本，仅展示已有样本，`configured` 均为 false。不会列出策略、路由、路径、凭据、请求标识、错误原文或草案。
3. `sampled` 表示保有该 ID 的记录，包含刚开始授权和已取消的请求。未采样时所有计数为 0，最近结果和时间均为 null。重启或淘汰后可能恢复为未采样。计数按 ID 合并多个策略与版本，独立于配置切换，重启或重新建档后从零开始。
4. `capacity` 只限制有样本的 ID 数。达到 512 项后新 ID 可替换空闲项，`evictions` 为本进程累积淘汰数。授权中或持有报告槽的 ID 保留至释放。观测不新增业务准入限制。

## 二、结果与排空

| 字段 | 口径 |
|---|---|
| `inFlight`、`reportPending` | 当前占用的授权位和报告槽。报告从授权前预留到拒绝释放，或保留至长流结束、排队、重试并完成投递。两数可重叠，不相加 |
| `allowed`、`denied`、`unavailable`、`busy` | 同原全局授权计数。拒绝含本机输入不合规与插件业务拒绝，不可用含离线和有样本的撤下后授权，繁忙含授权或报告槽耗尽。授权完成前取消不计结果 |
| `lastAuthorization` | 最近完成的授权结果为 `allowed`、`denied`（插件业务拒绝）、`rejected`（本机输入拒绝）、`busy`、`offline`（连接时套接字不存在或拒绝连接）、`unavailable`（其他不可用），无结果为 null |
| `reportAcknowledged`、`reportFailed`、`reportRetries` | 按原 ID 记最终确认、最终失败和实际额外投递次数。授权未通过时不计完成事件 |
| `lastReport` | 最近报告终态 `acknowledged`、`failed`，无终态为 null。投递失败不改授权结果 |
| `lastAuthorizationAt`、`lastReportAt` | 相应结果的记录时间，RFC 3339 UTC 毫秒，尚无结果为 null |

不同版本使用不同 ID。切换后先核对生效版本和引用，确认旧 ID 两项占用均为零，再核对报告失败增量和旧账本。在同一实例的同一就绪版本内，已移除且有样本的 ID 两项占用归零，表示没有待发调用。网关超时后插件仍可能完成写入，须单独核对结算。最近结果不能判断当前存活。引用被移除的旧 ID 可在空闲淘汰后消失。

### 1、换版时的授权顺序

启用宿主时，每次恢复、发布或回滚生效都会记录版本号和各插件 ID 连续被引用的起始版本。表只保留当前策略中的 ID，最多 4096 项，与 512 个观测样本独立。预览和失败的发布不改变表。启动时恢复失败保留待修复版本号，生效表为空。

在发布串行区内，先在观测锁外准备表和新快照，再持有同一把观测锁切换两者。旧表和旧快照在锁外释放。状态查询在这把锁下读取版本、引用和样本，随后在锁外合并与排序。授权在同一把锁下按请求快照的版本判定，并登记占用。

- 先登记授权，后移除引用。授权继续，报告名额在授权结束前预留。长流和重试沿用原 ID、请求 ID 与配置版本。
- 先移除最后一条引用，后尝试授权。ID 不存在或请求版本早于连续引用的起点、晚于当前版本时，返回 503。只累计全局不可用与已有样本的不可用，不创建样本，不发送凭据，不预留报告。
- 从版本 11 切换为 12 仍引用同一 ID 时，版本 11 的请求仍可登记。若版本 12 移除，版本 13 又恢复该 ID，版本 11 的迟到请求仍会被拒绝。连续引用期间只修改配置参数或解绑单条路由不会撤销旧快照。

## 三、验证范围

验证关闭、空闲、配置去重、业务拒绝、离线、凭据本机拒绝、容量耗尽、在途取消、长流切换、失败重试、满表淘汰与旧 ID 保留。回环演练核对权限、状态读取无副作用、独立归零和回退。启用前后的安装步骤见[本机插件指南](../../10-developer-api/04-plugins.md)。
