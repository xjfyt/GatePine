# 流式请求的内存排查与可选分配设置

> **对应代码**
> - `src/sse.rs`、`src/ai/adapters/sse.rs`、`src/llm/usage.rs` — 行分片、单事件容量与大缓冲回收
> - `scripts/stream_bench.py` — 逐流核对、周期排空和空闲窗口
> - `Dockerfile`、`deploy/compose.stream-memory.yaml` — 使用 glibc 的官方项目镜像及独立覆盖文件
>
> **维护提示** — 改动镜像基础系统、分配器、代理读写尺寸或 SSE 单事件预算后重新对照
> **最后验证** — 2027-01-01，Linux x86_64 隔离容器中对同一二进制做过四批共 28 轮测试。结果只适用下述场景

## 一、从症状判断下一步

1. 记录网关版本、工作线程数、服务类型、活动请求、推理流、节点在途数、空闲上游连接、常驻内存和描述符。分别看网关进程的 RSS 与容器整体用量，避免把流量发生器和文件缓存归到网关进程。
2. 在同一进程反复进行建流、换版、取消和排空。每轮至少保留一个已结束的大事件，再持续传输小事件。用同一批输入分别跑 `raw`、`passthrough`、`chat`、`responses`。前两种核对普通代理与用量观察，后两种还涉及协议转换。具体预算见[流式处理](../04-modules/02-streaming.md)。
3. 停止新流量，核对旧流与上游在途是否归零。保留连接池的场景，空闲等待至少要跨过回收周期。描述符持续增加时先定位未结束的连接。换版后只在旧流关闭时恢复的增长，需要核对旧流持有的对象。大包后上升但后续平台稳定时，再做分配设置对照。
4. 对比暖机之后相同位置的采样值。进程重启、流量模型和配置变动均应分批记录。若较低阈值仍有增长，继续跟踪分配栈、活跃对象数与多轮空闲趋势。任何一次 RSS 下降都不能独立排除泄漏。

## 二、复测同一构建

在没有客户流量的测试机上运行。选择 Linux、glibc、无外部模型依赖的环境，准备发布构建。下例需要约 8 分钟。测试进程与其启动的子进程继承同一设置，只采样网关的 RSS。四批顺序固定，最后重复默认组，便于识别环境漂移。

```bash
mkdir -p work
for profile in default 65536 131072 repeat; do
  (
    unset GLIBC_TUNABLES MALLOC_MMAP_THRESHOLD_
    case "$profile" in
      65536|131072) export GLIBC_TUNABLES="glibc.malloc.mmap_threshold=$profile" ;;
    esac
    TOKIO_WORKER_THREADS=2 python3 -B scripts/stream_bench.py \
      --binary target/release/gatepine --mode chat --streams 128 \
      --duration 11 --idle 5 --cycles 7 --stop-rss-mib 256 --stop-open-fds 400 \
      >"work/chat-$profile.json" 2>"work/chat-$profile.samples"
  ) || exit 1
done
```

`357e6c1` 的 Linux x86_64 发布构建，在独立网络空间、1 核上限、1 GiB 容器内依次运行。每条流先发 248 KiB 正文，后续每秒 5 个小增量，每轮 16 条慢读、16 条预定取消，其余 112 条正常完成。每批七轮均完成内容、计量、发布和排空检查，各轮空闲末次均为 26 个文件描述符。空闲 5 秒适用于本脚本主动关闭的上游，不能据此判断普通连接池到期。主机另有隔离的低速长测，数据只作内存对照。

| 分配设置 | 采样峰值 MiB | 第 2 至 4 轮空闲中位数 MiB | 第 5 至 7 轮空闲中位数 MiB | 差值 MiB |
|---|---:|---:|---:|---:|
| 默认 | 88.094 | 87.445 | 88.055 | +0.610 |
| 固定 65536 字节 | 49.953 | 24.180 | 24.367 | +0.187 |
| 固定 131072 字节 | 57.242 | 29.441 | 29.586 | +0.145 |
| 再次默认 | 87.891 | 86.945 | 87.859 | +0.914 |

[glibc 分配参数](https://sourceware.org/glibc/manual/latest/html_node/Memory-Allocation-Tunables.html)说明默认阈值会随分配变化。显式指定后关闭动态调整。因此固定 131072 字节的结果也可能明显不同。较低阈值可让更多大块在释放时单独归还给操作系统，也可能增加映射、解除映射和缺页成本。上线前须对同一部署的普通反代、上传、下载、长流首个有效输出和固定速率 P99 进行对照。当前数据不足以将阈值作为通用默认值。

## 三、只对 GatePine 容器启用

项目的 Debian 镜像可选用 `deploy/compose.stream-memory.yaml`。该文件仅向网关进程传入固定的 65536 字节阈值。不会启动其他服务，也不改变连接、模型并发、工作线程或端口。若本来已设置 `GLIBC_TUNABLES` 或其他分配器，应先合并并重新验证。其他 libc、macOS、静态链接的不同运行环境不能直接套用此结果。

在仓库根目录先检查合并结果。覆盖顺序按 [Docker Compose 的多文件规则](https://docs.docker.com/compose/how-tos/multiple-compose-files/merge/)。只输出校验状态，避免在日志中展示部署凭据。

```bash
docker compose -f compose.yaml -f deploy/compose.stream-memory.yaml config --quiet
```

如已有部署，保留原项目名、卷名和全部必需覆盖文件。在维护窗口排空连接并核对冷备，确认已有本地镜像后才执行重建。以下命令只适用于之前仅使用基础文件的部署。

启用内存设置时执行以下命令。

```bash
docker compose -f compose.yaml -f deploy/compose.stream-memory.yaml up -d --no-deps --no-build --force-recreate gatepine
```

需要恢复原配置时，移除内存覆盖文件，保留其他业务覆盖文件。

```bash
docker compose -f compose.yaml up -d --no-deps --no-build --force-recreate gatepine
```

重建会中断未结束连接。服务起来后核对配置版本、站点响应、[小时历史](./12-hourly.md)和[长流指标](./05-stream-bench.md)。若同条件错误率、首个有效输出或尾延迟明显变差，恢复原配置。不要通过持续重启掩盖资源增长。
