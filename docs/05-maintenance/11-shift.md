# 多目的地热点切换和空闲连接回收

> **对应代码**
> - `scripts/pool_shift.py`、`tests/test_pool_shift.py` — 回环负载、连接收支和验收规则
> - `scripts/bench.py`、`scripts/smoke.py` — 隔离网关、上游、发布、响应校验与资源采样
> - `src/workers.rs`、`src/proxy/client.rs`、`src/proxy/http1.rs` — 工作线程、池键、共享余量和空闲清理
>
> **维护提示** — 变更工作线程分配、池上限、空闲时限或固定速率口径时复核
> **最后验证** — 2027-01-01，macOS ARM64 的 Python 3.9.6 和 3.12.13 各通过 11 项回归。另用单工作线程短测，33 条回源同时完成后保留 33 条，其中 1 条借用共享额度。完整矩阵另见[工程进度](../../PROGRESS.md)

## 一、验证目标

在同一进程内观察旧热点什么时候释放回源套接字，流量切回来需要重新建多少连接，以及固定到达率下的首轮和后续延迟。多目的地测试与独立突发测试使用相同版本的二进制。每次命令只启动一个临时网关，使用新数据目录、随机临时身份、回环监听和本机测试上游。可以放在已具备 Python 3.9 及以上版本和网关二进制的无网络 Linux 容器中执行。

运行前检查进程打开文件数上限，建议至少 2048。Linux 需能读取本次子进程的 `/proc`。使用正式构建，记录 CPU、内存和容器限制，逐组串行执行。不要与吞吐、其他压测或编译争用同一机器。以下命令在仓库根目录执行，构建方法见[性能验证手册](./04-performance.md)。

## 二、切换热点

先用 `--quick` 检查环境和结果格式。正式运行去掉该参数。以下每组约需 3 分钟。标准输出保存 JSON，标准错误包含阶段和资源采样，重复测量请使用新的文件名。

```bash
mkdir -p work
python3 -B scripts/pool_shift.py --origins 4 --workers 2 --quick
for pair in "2 8" "64 2" "64 8"; do
  set -- $pair
  python3 -B scripts/pool_shift.py --origins "$1" --workers "$2" \
    --rate 600 > "work/shift-$1-$2.json" 2> "work/shift-$1-$2.log" || exit 1
done
python3 -B scripts/pool_shift.py --origins 64 --workers 8 --rate 600 \
  --pool-keys 512 --pool-idle 1 > work/shift-512.json 2> work/shift-512.log
```

1. 在 100 个站点、100 个服务、1000 条路由中只访问前 `--origins` 个站点，各对应独立上游端口。目标数为 2 至 100 的偶数，默认 64。按端口列表等分为 A、B 组。只发布一次，不改配置或关闭旧上游。
2. `--workers` 为 1 至 16，默认 2。脚本给测试网关设置对应的 `TOKIO_WORKER_THREADS`，创建同样多的下游持久连接。先建立下游，再按 A、B、A 切换请求。每次切换后每条连接先轮访该组全部目的地一次，随后在该组持续轮访 40 秒。逐个响应核对状态码、端口、改写路径及查询串。完成后关掉下游，所有上游继续监听并观察 40 秒。
3. 明文 HTTP/1 回源空闲 30 秒后可过期，清理任务每 5 秒巡查一次。池键提前被淘汰时也可能更早断开。40 秒是本实验的观察窗口，不能据此对任意部署承诺固定回收时限。短模式的持续期和最后观察期各只有 1 秒，不要求超时回收。
4. `--rate` 为每秒总计划请求数，范围 100 至 2000，默认 600。每个窗口从共同起点按绝对时刻调度，连接轮流负责槽位，每条连接同时至多一个请求。迟发在 100 毫秒内允许补发，超出记为漏发。等待前一个请求的时间计入迟发。首轮覆盖所有端口，部分小组只有数个样本，P99 此时可能等于最大值。

## 三、单独核验空闲余量

使用 `--burst N` 单独启动一个目的地，等待 N 个回源连接同时抵达才放行响应。关闭客户端后读取上游仍打开的连接和网关的共享余量，再检查空闲期结束后的释放。N 范围从工作线程数到 576。此模式不叠加固定速率流量。大组要预留足够的文件描述符。

```bash
python3 -B scripts/pool_shift.py --workers 1 --burst 72 > work/burst-default.json
python3 -B scripts/pool_shift.py --workers 1 --burst 72 --pool-idle 1 > work/burst-one.json
python3 -B scripts/pool_shift.py --workers 8 --burst 576 > work/burst-shared.json
```

默认每个明文池可留 32 条基础空闲连接，再借最多 32 条，全进程共可额外借用 256 条。单工作线程 72 条同时完成时预期留 64 条，其中借用 32 条。8 个工作线程、576 条同时完成时预期最多留 512 条，其中借用 256 条。显式 `--pool-idle` 为 1 至 256，会关闭借用。测试按实际注册池数检查总空闲上限，并对比预期留存与实测。空闲期结束后借用应归零。此限额只限制空闲连接，业务并发的保护配置见[服务维护](../04-modules/05-maintenance.md)。

## 四、判断结果

| 字段 | 解释 |
|---|---|
| `baseline`、`phases[].after`、`idle` | 依次为发布完成且尚无业务请求、各窗口结束和最终空闲快照。网关 RSS 以 MiB 计，Linux 另看 `openFds`。上游每组的 `accepted`、`closed`、`open` 和 `peakOpen` 只统计回源套接字 |
| `pools` | `created - evicted = registered`。注册数受 `capacity` 限制，借用受 `reserveCapacity` 限制。空闲套接字全关后池键仍可能留在注册表。默认最多 256 个池键，`--pool-keys` 取 1 至 1024 |
| `phases[]` | 首轮 `first` 和后续 `steady` 分开。看 `planned`、`completed`、`missed`、`minOriginsPerClient`、`connectionsAdded`、`keysCreated` 和 `keysEvicted`。回源复用次数由成功响应数减新建连接数推算，只适用本实验的一请求一次直连回源条件 |
| `endToEndMs`、`dispatchLagMs`、`requestMs` | 从预定时刻到收全正确响应、从预定到实际发起、从实际发起到收全响应。各自合并全部客户端样本，用最邻近秩取直方图区间上界。调度 P99 偏高时先检查压测端 |
| `previousGroupClosedSeconds` | 从首轮切到新组开始算，直到上一个组最后一个回源套接字关闭。在最终结算时仍有连接则为 `null`。允许注册表淘汰与过期巡查两种回收路径 |
| `sampling` | 网关进程 RSS、描述符采样峰值和最后读数。瞬时峰值可能落在采样点之间。默认任一采样 RSS 超过 256 MiB 即停止，可配置 `--stop-rss-mib` |

`ok=true` 且 `assessment=completed` 只表示当前样本通过。短模式标为 `rehearsal`。漏发、响应错误、未覆盖预期目标、池计数不符、完整窗口仍有冷组连接或最终未排空都会使程序非零退出。Linux 完整观察期末的描述符比基线多出 2 个以上也判为失败，保留少量管理连接波动空间。调度迟发的 P99 超过 1 毫秒会给出警告。查阅 `flags`、`warnings` 和已完成的阶段，排除资源受限和压测端迟发后再复测。中止时使用 Ctrl+C，让脚本关闭测试网关和临时目录。

轮访确认的是每条下游连接实际命中的目标。池指标的 `reactors` 只统计采样时留存的池键对应的运行时数量，无法单凭汇总量断言每个线程的精确分布。比较相同架构、二进制、资源和请求条件下的默认与显式配置，重点核对回切时重连、P99、空闲保留与淘汰代价。RSS 不回落不能单独判定泄漏。长稳和饱和吞吐需另按[性能验证手册](./04-performance.md)及[固定到达率对照](./08-fixed-rate.md)执行。
