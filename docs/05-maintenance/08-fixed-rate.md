# 固定到达率下的 HTTP/1.1 延迟对照

> **对应代码**
> - `scripts/native-comparison/run.py` — 隔离容器、参数、交替测量和判定
> - `scripts/native-comparison/load.rs` — 请求计划、响应校验和延迟采样
> - `tests/test_native_compare.py` — 结果与命令行约束
>
> **维护提示** — 修改到达计划、迟发上限、计时窗口或 GP-04 判据时复核
> **最后验证** — 2027-01-01，开发阶段静态核对，容器实测与验收结论另记

## 一、选择负载

先按[性能验证手册](./04-performance.md)运行不带 `--rate` 的饱和吞吐对照，确认双方和直连上游能持续承受计划速率。再用完全相同的镜像、CPU 和正文大小测固定速率。两次测量分开保存。下面以每秒 2,000 个计划请求为例。需要本机已有镜像、Docker 和三个可用的逻辑 CPU，编号按实际环境调整。

```bash
mkdir -p work
python3 -B scripts/native-comparison/run.py \
  --gatepine-image gatepine:local --rust-image rust:trixie \
  --nginx-image nginx:stable-alpine --pin-cpus 0,1,2 \
  --response-bytes 4,16384 --concurrency 16 \
  --rounds 5 --warmup-ms 2000 --window-ms 10000 \
  --rate 2000 --require-p99 \
  > work/native-fixed.json 2> work/native-fixed.log
```

`--rate` 适用于单个窗口的总到达率，范围 100 至 20,000 次/秒。指定后只测固定到达率，此时不能使用 `--require-throughput`。`--concurrency` 为并行线程上限，每线程至多一个未完成请求。预热和计时各自的计划数都须至少等于线程数。沿用内部 Docker 网络、全新数据卷与已解析的本地镜像标识，不对宿主发布端口。可用 `--reference-image` 比较两次 GatePine 构建。保留每次结果中的镜像、限制和参数。

## 二、时间与请求如何核对

每个参数组合先测一次直连上游，再逐轮交替两个代理的顺序。每个窗口先按目标速率单独预热，等在途请求全部结束后读取上游连接计数，再在同一批客户端连接上开始计时。预热失败也保留整批结果。

计划数取每秒到达率乘以窗口秒数后向上取整。从共同起点开始，第 `i` 个槽位的偏移为 `floor(i × 1000000000 / rate)` 纳秒，序号从 0 开始。每线程先负责一个不同槽位，后续线程空闲时从同一个原子计数器领取下一序号。前一个请求的完成时间不会重置后续计划。允许在 100 毫秒延迟内补发，已超过这一限度的槽位直接计为漏发。请求失败不重放。线程数、时间窗和到达率共同限制在途数与保存的样本数。

| 字段 | 含义 |
|---|---|
| `direct`、`fixed[]` | 直连和两侧代理的单窗口结果。多个参数组合分别在 `cases[]` 中 |
| `requests`、`dispatched`、`notDispatched` | 计划数、实际发起数、超出迟发上限的漏发数。后两者之和等于计划数 |
| `errors` | `notDispatched + ioErrors + incorrectReplies`。校验 HTTP 状态、长度和逐字节正文，传输失败或校验失败都不计入有效吞吐 |
| `warmupSuccess`、`warmupErrors` | 两者合计等于预热计划数。`warmupNotDispatched`、`warmupIoErrors`、`warmupIncorrectReplies` 分列预热错误 |
| `ms`、`rps`、`bodyMiBps` | 窗口用时至少等于计划时长，包含最后在途请求完成所用的超出时长。速率按正确响应数和实际时间计算。预热不计入 |
| `clientConnectionsAdded`、`originConnectionsAdded` | 计时期间新增的客户端连接和上游连接 |
| `dispatchLagMs` | 计划时刻至实际发起，覆盖所有发起尝试，包括最终失败的尝试 |
| `latencyMs` | 发起到完整校验结束，含需要时的建连，仅正确响应 |
| `scheduledLatencyMs` | 计划时刻到完整校验结束，计入等待客户端线程的时间，仅正确响应 |

各时间分布给出 P50、P95、P99。按微秒向上取整后，取排序中排名向上取整的实际样本，结果用毫秒表示。没有样本时对应分位数为 `null`。不能把两个分别计算的分位数相加来推算完整延迟。

## 三、怎样判断

1. 检查 `errorFree`、`overloaded` 和每个窗口。直连、任一代理的预热或计时有漏发，或实际耗时超出对应计划时长 10% 以上，都会标记过载。任一错误或过载都使脚本返回非零。保留整轮，降低到达率或检查负载端与上游后用新参数重测，不能删掉慢窗口。
2. 查看 `median` 下各端的 `fixedRps`、`fixedLagP99Ms`、`fixedP99Ms` 和 `fixedScheduledP99Ms`。这几项分别取各轮有效吞吐和三种 P99 的中位数。单轮缺少样本对应的整组分位数为空。若调度延迟突出，先对照直连及 CPU 争用，不把负载端抖动归因于网关。
3. `fixedP99WithinLimit` 要求无错、未过载，且 GatePine 计划到完成 P99 的中位数不超过基线的 1.2 倍。门槛按未舍入显示比值的原始分位数比较。`--require-p99` 会令超限返回非零。没有此开关时，正常退出仅能说明无错且未过载。
4. 此结果对应隔离环境内的 HTTP/1.1 工作量。要判断 [GP-04](../09-archive/plans/2026-12-31-next-stage.md)，还需结合饱和吞吐、同条件复测与独立负载机的结果。直连或代理调度延迟异常时保留说明，临界结果复测。
