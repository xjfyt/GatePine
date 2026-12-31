# 本地性能回归与长时间观测

> **对应代码**
> - `scripts/bench.py` — 回环上游、负载、热发布与进程内存采样
> - `scripts/comparison/run.py` — 容器对照与多组吞吐判定
> - `scripts/comparison/client.mjs` — 内容核验、计时和错误统计
> - `scripts/smoke.py` — 管理 API 客户端与本地测试服务
> - `src/runtime.rs` — 配置准备、版本切换和监听生命周期
> - `src/metrics.rs` — 进程内请求与错误计数
>
> **维护提示** — 路由配置、发布接口、测试负载、内存或延迟口径变化时同步更新
> **最后验证** — 2026-12-31

## 一、运行短测

从仓库根目录执行命令。需要 macOS 或 Linux、Python 3.9 及以上版本和本机构建的可执行文件。脚本只使用 Python 标准库，独立创建临时目录、临时凭据、默认两个回环上游和一个网关子进程。所有连接都指向 `127.0.0.1` 的临时端口。测试不会连接已有管理台或加载正式配置。

```bash
mkdir -p work
python3 -B scripts/bench.py --binary target/release/gatepine \
  --duration 10 --concurrency 8 --publish-every 2 > work/bench.json
```

每轮结束后，标准错误流输出该轮摘要。标准输出为最终 JSON。请求失败、收到错误内容、版本异常、服务退出等会令脚本返回非零状态。命令退出时，脚本关闭临时实例并清理目录。使用调试构建时，把 `--binary` 改成 `target/debug/gatepine`，结果只用于功能检查。

## 二、理解负载与指标

网关使用一个 HTTP 监听、100 个模拟域名和 100 个服务。每个域名有 10 条分段前缀路由。初次发布后，脚本先请求全部 1,000 条路由，再采样空闲基线。计时阶段用 HTTP/1.1 长连接连续发送 GET，每个工作线程同一时间只保留一条在途请求。

默认模式下周期发布会对调两台上游，要求版本号递增。客户端检查状态码、实际返回的上游端口、去前缀后的路径和查询参数。跨越版本切换的请求允许由任一版本完成。发布返回后另发两条探测请求，确认两组服务均已切换。整个过程保留普通流量。

| 字段 | 口径 |
|---|---|
| `baselineRssMiB` | 首次完整遍历后，基线空闲窗口的网关进程 RSS 中位数 |
| `cycles[].idleRssMiB` | 关闭当轮客户端、等待排空后，空闲窗口的进程 RSS 中位数 |
| `cycles[].peakSampledRssMiB` | 负载前后与执行期间的采样最大值，短峰值可能落在采样间隔内 |
| `cycles[].successPerSecond` | 通过内容检查的计时请求数除以实测时长，包含并发发布和客户端开销 |
| `cycles[].p99Ms` | 从请求发起到完整响应校验结束的耗时。合并所有线程的直方图，按最近秩取桶上界，100 毫秒内粒度 10 微秒，此后 1 毫秒 |
| `cycles[].hotPublishes` | 该轮负载中确认切换成功的发布次数。初次配置单独计入版本号 |
| `gatewayRequests` | 网关累计请求，含预热及版本核验探测。计时请求数仅统计在各轮 `requests` 中 |
| `rssDeltaMiB` | 最后一轮空闲 RSS 与初始基线之差，便于定位持续增长趋势 |

Linux 读取目标进程的 `VmRSS`，macOS 读取 `ps` 的 RSS。客户端和回环上游运行在 Python 进程中，未计入网关 RSS，但会争用同机 CPU。此工具适合同机同构建参数的纵向回归。比较 Nginx 或判断极限吞吐时还需独立压测机、相同上游及 TLS、日志、CPU 与内存设置。

### 1、独立目的地与连接池

100 个服务可以复用同一对回源地址。显式设置 `--origins` 为 2 至 100 时，脚本使用异步回环上游和不同端口，客户端轮转访问，发版后逐个探测目的地。与默认测试相比，客户端和上游的运行方式有变化，比较时两边都显式指定目标数量。以下命令在 Linux 上依次运行三种组合。

```bash
mkdir -p work
for pair in "2 8" "64 2" "64 8"; do
  set -- $pair
  TOKIO_WORKER_THREADS="$2" python3 -B scripts/bench.py \
    --origins "$1" --concurrency 8 --rate 600 --duration 6 --cycles 2 \
    --baseline-idle 0.5 --publish-every 0 --drain 1 --idle 1 \
    --sample-every 0.5 --sample-fds > "work/pools-$1-$2.json" || exit 1
done
```

- `origins` 与 `configuredWorkers` 分别记录目的地数和显式工作线程配置。看每轮 `originsHit` 和 `minOriginsPerClient` 确认实际覆盖。客户端数与线程数的对应关系要结合实测判断。
- `baselineUpstreamPools`、每轮的 `upstreamPools` 与 `idleUpstreamPools` 来自[管理指标](../10-developer-api/01-management-api.md)，分别对应基线、负载结束和空闲结束。旧二进制未提供该字段时为 `null`。注册数是采样时同时留存的键数，`reactors` 只统计这些键对应的运行时。累计创建减累计淘汰应等于注册数。
- 对照每轮新增回源连接数 `originConnectionsAdded`、淘汰增量、P99 与文件描述符。开启周期发布时新增连接包含版本检查流量。可用 `--pool-idle 1` 至 `--pool-idle 256` 观察显式池上限，此时明文 HTTP 的共享余量关闭。容量对照先使用默认值。

如果 64 个目标、8 个工作线程在空闲超时前持续重建连接，先核对 `registered` 是否到顶、`evicted` 是否持续上升。保持相同条件，额外传入 `--pool-keys 512 --pool-idle 1` 再跑一组。前者允许最多 512 个池键，后者把每池空闲额度固定为 1。此组合适合验证大量低并发目标，单个热点可能因空闲额度不足频繁重连。比较每轮新增连接、吞吐、P99、RSS 和描述符峰值后，再决定是否采用。实际部署通过 `GATEPINE_POOL_KEYS` 和 `GATEPINE_POOL_IDLE` 设置。容量按键计算，不能直接换算成打开的套接字数。

## 三、预演与长期内存观测

先用预演检查临时实例能否正常发布、采样和退出。正式观测请在可连续运行的机器上选择 `24h` 或 `72h`，避免休眠和其他高负载任务。预演耗时约 28 秒，通过只能说明流程跑通，不能据此判断长时间的内存表现。

### 1、选择运行时长

以下命令分别执行预演和 24 小时观测。运行 72 小时观测时，将第二条测试命令中的 `24h` 和两个输出文件名中的 `24h` 一起改成 `72h`。脚本默认使用 `target/release/gatepine`。

```bash
mkdir -p work
python3 -B scripts/bench.py --profile quick \
  > work/soak-quick.json 2> work/soak-quick.log
python3 -B scripts/bench.py --profile 24h \
  > work/soak-24h.json 2> work/soak-24h.log
```

| 预设 | 初始空闲基线 | 轮数 | 每轮负载、排空、空闲 | RSS 采样间隔 | 负载阶段发布间隔 |
|---|---|---|---|---|---|
| `quick` | 1 秒 | 9 | 2 秒、0.25 秒、0.75 秒 | 0.25 秒 | 1 秒 |
| `24h` | 10 分钟 | 24 | 45 分钟、5 分钟、10 分钟 | 10 秒 | 60 秒 |
| `72h` | 10 分钟 | 72 | 45 分钟、5 分钟、10 分钟 | 10 秒 | 60 秒 |

预设固定每轮各阶段时长、轮数、初始空闲时长和采样间隔。总运行时间还要加上初始基线、全路由预热、进程启停与采样开销。三个预设默认用 `--concurrency 2 --rate 100`，合计每秒最多发起约 100 次计时请求。客户端落后时不会集中补发。未选预设的普通短测默认 8 并发，不限制发送速率。

长测可将 `--publish-every` 设为至少 30 秒且小于 2,700 秒。加跑同条件的 `--publish-every 0` 对照组，可以观察关闭持续换版后内存变化是否仍然存在。每个组使用不同文件名，结果留在本机 `work/` 中。

在共享主机上排查热发布开销时，可以先运行两组各 20 轮的短测。每组重新启动临时网关，先校验 1000 条路由。每轮负载 3 秒、排空 0.25 秒、空闲 0.75 秒，按 0.25 秒间隔采样。第一组在负载期间每秒发布一次，第二组仅保留初始发布。

```bash
mkdir -p work
for interval in 1 0; do
  TOKIO_WORKER_THREADS=1 python3 -B scripts/bench.py --duration 3 --cycles 20 \
    --concurrency 2 --rate 100 --publish-every "$interval" \
    --drain 0.25 --idle 0.75 --sample-every 0.25 \
    > "work/rss-$interval.json" 2> "work/rss-$interval.log" || exit 1
done
```

比较两组的 `gatewayErrors`、每轮发布数、`sampling.peakSampledRssMiB` 和各轮 `idleRssMiB`。这两组未选长期观测预设，不生成 `assessment`。保持相同的进程资源限制，避免同机同时运行吞吐对照。

Linux 上可给上述命令加 `--sample-fds`，通过 `/proc/<pid>/fd` 统计网关子进程打开的文件描述符，只计数，不读取链接目标。需要能够读取该进程的 procfs 目录。没有访问权限时测试失败并保留已完成的轮次，不能把缺失样本当成零。

- `sampling.baselineOpenFds`、`peakSampledOpenFds` 和 `lastOpenFds` 分别对应基线末次、全程最高和最后一次采样。
- 每轮的 `revision` 标记结束时的配置版本。`idleEndOpenFds` 是最后一次空闲采样的描述符数，与 `idleRssMiB` 的空闲阶段中位数口径不同。预设模式的逐次采样还包含 `openFds`。
- 对照相同负载下有无热发布的空闲窗口，结合 RSS 和连接复用记录判断增长阶段。描述符也包括文件、管道及事件通知，不能直接作为回源连接总数。

### 2、检查采样与判定

运行中可以用 `tail -f work/soak-24h.log` 查看每次采样的轮次、阶段、累计秒数和 RSS，以及每轮结束的汇总。向脚本发送 SIGINT 或 SIGTERM 会停止工作线程、关闭临时网关并清理测试目录。报告保留已完成轮次和采样摘要，分别以 130 或 143 退出。

最终 JSON 的 `sampling` 包含样本数量、全程采样峰值、最长采样间隔和总耗时。先检查 `assessment.status`，再看 `assessment.flags` 或 `error`。

| 状态 | 含义与处置 |
|---|---|
| `rehearsal` | 预演正常结束。仍需单独运行长测 |
| `within_limits` | 选定的长测完整跑完，采样和负载满足下述检查，RSS 在设置的阈值内 |
| `review` | 已跑完但至少一项检查异常，返回非零。按标记复核内存、换版或负载条件 |
| `incomplete` | 观测中断、请求或版本核验失败，或 RSS 超过停止阈值，返回非零。处理原因后重新运行 |

默认采样值超过 `--stop-rss-mib 256` 即中止测试。这是采样时的保护措施，不能限制两次采样之间的内存峰值。其余检查按以下口径执行。

1. 前 3 轮用于预热。从第 4 轮起，任一轮空闲 RSS 中位数超过 `--max-idle-mib 64` 时标记 `idle_limit`。取第 4 至 6 轮和末 3 轮的空闲中位数各自再求中位数，得到 `firstWindowMiB` 和 `lastWindowMiB`。后者减前者为 `growthMiB`，超过 `--max-growth-mib 8` 时标记 `idle_growth`。
2. 启用热发布时，任一轮没有成功换版会标记 `missing_publish`。长测还检查各轮换版次数是否低于计划的 90%，成功请求速率是否低于 `--rate` 的 80%，以及最长采样间隔是否超过 60 秒，对应 `low_publish_count`、`low_traffic`、`sampling_gap`。
3. 长测取第 4 轮起各轮结束时间和空闲 RSS 中位数，计算每两点之间的增长速率，再取中位数，记为 `medianSlopeMiBPerHour`。它用于观察趋势，不单独触发失败。持续上升时结合活跃连接、文件描述符、分配器和缓存状态定位。仅凭 RSS 变化无法确认或排除内存泄漏。

## 四、Linux 容器对照

**当前吞吐验收目标是每个约定场景的 GatePine 成功吞吐中位数达到同条件 Nginx 的 100% 或以上，且请求核验无错误。** 逐组保留吞吐、错误和 P99 数据。预演和单组短窗口结果只能用于排查回归，不能替代完整对照。

### 1、准备与运行

先在本地准备 `nginx:alpine`、`node:24-alpine` 与目标架构下构建的 GatePine 镜像。工具按本地镜像 ID 运行，使用内部 Docker 网络，不发布宿主端口。每组重新创建网关、上游、负载发生器与临时账号，结束后清理该组容器与网络。

```bash
mkdir -p work
docker build -t gatepine:local .
python3 -B scripts/comparison/run.py --gatepine-image gatepine:local > work/comparison.json
```

各容器分别限制为 2 CPU 和 512 MiB。Nginx 配置 2 个工作进程，关闭访问日志和响应缓冲，回源启用 keep-alive。GatePine 配置 2 个数据面工作线程，另由主线程接受连接和执行管理任务，开启内置指标与访问记录。上游检查 Host、方法、路径和查询参数。客户端检查 HTTP/1.1、状态码、完整响应字节数和内容。

默认用 4 字节响应、16 并发预热后测吞吐，再以每秒 2,000 次请求测固定负载延迟。两种测试分别运行 3 轮，每个窗口 2.25 秒，轮次之间交换两个网关的先后顺序。以下示例对 2 种响应大小和 3 个并发级别分别运行较长窗口，并启用吞吐门槛。

```bash
python3 -B scripts/comparison/run.py --gatepine-image gatepine:local \
  --response-bytes 4,16384 --concurrency 4,16,64 --rate 2000 \
  --rounds 5 --warmup-ms 2000 --window-ms 10000 --require-throughput \
  > work/comparison-matrix.json
```

| 参数 | 默认值 | 允许范围及作用 |
|---|---|---|
| `--response-bytes` | 4 | 1 至 1,048,576 字节，支持逗号分隔的多个不同整数 |
| `--concurrency` | 16 | 1 至 64，支持逗号分隔的多个不同整数，和响应大小组合后最多 16 组 |
| `--rate` | 2,000 | 每秒 100 至 20,000 个计划请求，仅用于固定负载 |
| `--rounds` | 3 | 每组 1 至 9 轮 |
| `--warmup-ms` | 500 | 上游和两个网关各预热 100 至 10,000 毫秒 |
| `--window-ms` | 2,250 | 每个测量窗口 100 至 30,000 毫秒 |
| `--require-throughput` | 关闭 | 启用后任一组未达到吞吐门槛都会返回非零 |

### 2、核对结果

单组结果直接写入 JSON 根对象，多组结果分别保存在 `cases[]`。各组独立判断，不能合并不同响应大小和并发级别的请求量来抵消低于基线的结果。

1. 核对 `errorFree`、`median.gatepine` 与 `median.nginx` 下的 `measuredErrors` 和 `measuredErrorRate`。错误率按吞吐和固定负载窗口内合计失败次数除以总尝试次数计算。每轮的 `errorsByType` 区分传输失败、状态码、内容不符和未能发出的请求。有请求错误即返回非零。默认未启用吞吐门槛，单看退出码无法确认达标。
2. 比较 `median.gatepine.throughputRps` 与 `median.nginx.throughputRps`，查看 `ratio.throughputRps`、`roundRatios` 和各轮新增回源连接数 `upstreamSockets`。每轮按成功请求速率取整，`medianAtLeastNginx` 直接比较两端中位数，并要求 `errorFree` 为真和 Nginx 基线大于零。显示比值只保留四位小数，接近 1 时以该布尔字段为准。
3. 同时核对 `throughputP99Ms` 和固定负载下的 `fixedP99Ms`、`fixedScheduledP99Ms`、`fixedLagP99Ms`。后面三项分别衡量发起到完成、计划时间到完成和发起调度延迟。固定负载的未完成请求达到并发数的 16 倍时会暂停继续派发，持续积压超过窗口结束后 5 秒时将未派发部分计入错误。
4. 查看 `warnings`。吞吐达到直连上游速率的 90% 或以上时应检查上游和发压端是否饱和。这个比例只触发测量条件提示。固定负载实测时长超出设定窗口 10% 以上也会提示。排除同机调度、客户端积压与上游瓶颈后再复测，正式容量测量还需独立压测机、长窗口和生产配置。

## 五、使用独立 Rust 客户端交叉检查

原生对照保留同一份 Nginx 配置、网关管理流程和容器限额，另外使用 Rust 标准库编写的并行请求端和上游。预先准备本地镜像 `rust:1.97-bookworm`。运行时在临时卷中用镜像提供的 rustc 编译测试端，独立内部网络不发布端口。

```bash
python3 -B scripts/native-comparison/run.py --gatepine-image gatepine:local \
  --response-bytes 4,16384 --concurrency 16 --rounds 3 --window-ms 2250 \
  --require-throughput > work/native.json 2> work/native.log
```

每个客户端线程在同一时间只发一个请求，读取并校验完整响应后再开始下一次。先测直连，再对两端交替预热和计时。检查各轮错误数、计时期间新增连接以及有效请求速率。这里的 P99 取自饱和吞吐窗口，包含内容检查，不能直接与前一节每秒固定 2,000 次请求的 P99 比较。两种客户端和上游消耗不同，结果分开报告。若直接访问上游已经接近负载上限，或各轮波动过大，应更换独立机器复核。

有三个可用逻辑 CPU 时，可用 `--pin-cpus` 依次指定客户端、代理和上游的编号。三个编号必须不同。两个代理在同一个逻辑 CPU 上交替接受负载，Nginx 使用一个工作进程，GatePine 使用一个数据面工作线程，每个容器限 1 CPU 和 512 MiB。该操作不会让宿主机的其他进程避开这三个 CPU。先确认所在容器环境的 CPU 分配和本地镜像版本，再运行测试。

```bash
python3 -B scripts/native-comparison/run.py --gatepine-image gatepine:local \
  --rust-image rust:trixie --nginx-image nginx:stable-alpine \
  --pin-cpus 0,1,2 --response-bytes 4,16384 --concurrency 16 \
  --rounds 5 --window-ms 3000 --warmup-ms 750 --require-throughput \
  > work/native-pinned.json 2> work/native-pinned.log
```

`--rust-image` 指定编译和运行测试端的本地镜像，需提供 rustc、curl 和 POSIX shell。`--nginx-image` 指定对照镜像。保留结果中的镜像标识、限制和各轮原始值，复测时核对浮动标签是否变化。使用 `--require-throughput` 时，即使没有请求错误，只要任一场景吞吐未达到基线，脚本也会返回非零。

### 1、同配置比较两次本地构建

保留待比较的两份 GatePine 本地镜像，用 `--reference-image` 指定旧版。不要把同一个浮动标签分配给两端。先运行默认空策略，再比较策略较多的配置。以下标签仅为示例，需替换为本机已有的标签。

```bash
python3 -B scripts/native-comparison/run.py \
  --gatepine-image gatepine:candidate --reference-image gatepine:baseline \
  --policy-profile large --response-bytes 4 --concurrency 16 \
  --rounds 5 --warmup-ms 750 --window-ms 2500 --require-throughput \
  > work/policy-comparison.json 2> work/policy-comparison.log
```

`--policy-profile` 默认 `none`。`large` 只可用于两份 GatePine 镜像。脚本为双方分别发布相同的 512 条策略，给测试路由按序绑定末 8 条。每条策略均含 32 个不匹配测试来源的文档地址和一个自定义请求头。这样既测量查找与网段判断开销，也验证下游仍可完整取得响应。不同于普通 Nginx 对照，这组数据只表示新旧网关在该配置下的差异。

### 2、区分吞吐中位数与逐轮比较

`baseline` 为 `nginx` 或 `reference`，对应 `median` 中的同名记录。旧网关模式另有 `referenceMetrics`、`referenceVersion` 和 `medianAtLeastReference`。先检查两侧的 `measuredErrors`、`errorFree`、`originConnectionsAdded` 和直连容量。旧版镜像无法接受候选配置时，修正配置或选择可比版本后重测。

`medianAtLeastBaseline` 以两侧各自的有效吞吐中位数和正确性判定门槛。`roundRatios` 表示同一轮内两次相邻窗口的吞吐比，`pairedMedianThroughputRatio` 对这些比值取中位数。两种算法在机器负载变化较大时可能方向相反。应保留各个窗口，说明异常轮次并在独立机器上复测。跨批、跨包长和跨并发的数据不混作一次验收。


### 3、排查高并发下的重复建连

原生对照使用 HTTP/1.1，一个回源连接同时处理一次请求。并发提高时，对照 `originConnectionsAdded`、每轮成功请求、直连速率和 P99。每轮预热后仍反复新建连接时，应检查工作线程数量、每线程活跃的连接池和上游主动关闭的情况。配额按池计算，多个不同上游不能简单共用同一批连接。

默认明文 HTTP/1.1 每池基础空闲额度为 32 条，每池最多再借 32 条，全实例额外额度合计 256 条。借用不排队，余量耗尽时关闭放不下的空闲连接。取用、过期、移除或销毁连接池都会释放对应借用额度。设置 `GATEPINE_POOL_IDLE` 时使用指定的固定上限，不再借用。此参数不限制业务并发，限制在途请求使用服务的 `maxInFlight`。

脚本中的 Nginx 回源 `keepalive` 设为 64。压测前确认网关镜像所用的默认值和显式参数。使用 `--concurrency 4,16,64` 分别检查低并发、基础额度内和高峰情况。保留未通过的场景，不把不同并发的吞吐比平均。
