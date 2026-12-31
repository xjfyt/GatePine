# 本地性能回归与长时间观测

> **对应代码**
> - `scripts/bench.py` — 回环上游、负载、热发布与进程内存采样
> - `scripts/smoke.py` — 管理 API 客户端与本地测试服务
> - `src/runtime.rs` — 配置准备、版本切换和监听生命周期
> - `src/metrics.rs` — 进程内请求与错误计数
>
> **维护提示** — 路由配置、发布接口、测试负载、内存或延迟口径变化时同步更新
> **最后验证** — 2026-12-31

## 一、运行短测

从仓库根目录执行命令。需要 macOS 或 Linux、Python 3.9 及以上版本和本机构建的可执行文件。脚本只使用 Python 标准库，独立创建临时目录、临时凭据、两个回环上游和一个网关子进程。所有连接都指向 `127.0.0.1` 的临时端口。测试不会连接已有管理台或加载正式配置。

```bash
mkdir -p work
python3 -B scripts/bench.py --binary target/release/gatepine \
  --duration 10 --concurrency 8 --publish-every 2 > work/bench.json
```

每轮结束后，标准错误流输出该轮摘要。标准输出为最终 JSON。请求失败、收到错误内容、版本异常、服务退出等会令脚本返回非零状态。命令退出时，脚本关闭临时实例并清理目录。使用调试构建时，把 `--binary` 改成 `target/debug/gatepine`，结果只用于功能检查。

## 二、理解负载与指标

网关使用一个 HTTP 监听、100 个模拟域名和 100 个服务。每个域名有 10 条分段前缀路由。初次发布后，脚本先请求全部 1,000 条路由，再采样空闲基线。计时阶段用 HTTP/1.1 长连接连续发送 GET，每个工作线程同一时间只保留一条在途请求。

周期发布会对调两台上游，要求版本号递增。客户端检查状态码、实际返回的上游端口、去前缀后的路径和查询参数。跨越版本切换的请求允许由任一版本完成。发布返回后另发两条探测请求，确认两组服务均已切换。整个过程保留普通流量。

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

Linux 读取目标进程的 `VmRSS`，macOS 读取 `ps` 的 RSS。客户端和两台上游运行在 Python 进程中，未计入网关 RSS，但会争用同机 CPU。此工具适合同机同构建参数的纵向回归。比较 Nginx 或判断极限吞吐时还需独立压测机、相同上游及 TLS、日志、CPU 与内存设置。

## 三、重复运行与排查增长

下面的命令安排 24 轮，每轮负载 45 分钟、排空 5 分钟、空闲采样 10 分钟。额外预留首次全量请求、初始 10 分钟空闲基线和进程启停时间。运行 72 轮时把 `--cycles` 改成 `72`。请在可连续运行的测试机上启动，避免休眠或与其他高负载任务重叠。

```bash
mkdir -p work
python3 -B scripts/bench.py --binary target/release/gatepine \
  --cycles 24 --concurrency 16 --duration 2700 --drain 300 --idle 600 \
  --baseline-idle 600 --sample-every 10 --publish-every 60 \
  > work/soak.json 2> work/soak.log
```

建议在同等条件下加跑 `--publish-every 0` 的对照组。观察第 4 至 6 轮与最后 3 轮的空闲内存中位数、请求量和延迟。如果持续上升，结合活跃连接、文件描述符、分配器和缓存状态进一步定位。单次 RSS 上升不能确定存在内存泄漏。回归结果留在本机 `work/` 中。

## 四、Linux 容器对照

仓库提供 `scripts/comparison/run.py`。先在本地准备 `nginx:alpine`、`node:24-alpine` 与目标架构下构建的 GatePine 镜像。工具读取本地镜像 ID，使用内部 Docker 网络，测试期间不发布端口，每次创建新的网关、上游、负载发生器与临时账号。运行结束清理本次资源。

```sh
mkdir -p work
docker build -t gatepine:local .
python3 -B scripts/comparison/run.py --gatepine-image gatepine:local > work/comparison.json
```

两个网关分别限制到 2 CPU 和 512 MiB。Nginx 关闭访问日志和响应缓冲，2 个 worker，回源启用 keep-alive。GatePine 为 2 个工作线程，开启内置管理与指标。每个客户端检查 HTTP/1.1、状态与 4 字节响应。每组先预热，再以 16 并发测吞吐，另以每秒 2,000 次请求采集延迟。固定速率请求在发包队列达到 256 后会暂停继续派发，报告调度与请求端到端时延。

每次默认 3 个交替顺序的 2.25 秒窗口。此测试用于检测回归，尤其要看上游是否大量重连。报告按各轮中位数汇总，区分实际调用后的 P99 和包含排队调度的 P99。同机系统调度会影响结果。正式容量测量仍需不同物理机、长窗口和生产配置。
