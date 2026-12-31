# Responses 函数长流对照

> **对应代码**
> - `scripts/stream_bench.py` — 生成函数定义、参数增量与回环终态，逐流验收
> - `tests/test_stream_bench.py` — 边界、协议与可选二进制回归
> - `src/ai/responses/events.rs` — 网关逐事件转换
>
> **维护提示** — 改动 Responses 能力、标识、参数、事件预算或用量口径时同步复核
> **最后验证** — 2027-01-01，macOS ARM64、Python 3.12 单测覆盖[函数调用](../09-archive/specs/2027-01-01-ai-tools.md)的样本预算、分帧、标识、快照及模拟的 Linux 采样。真实网关与长流结果另见[工程进度](../../PROGRESS.md)

## 一、选择对照组

遇到大量并发的流式函数请求时，可分别检查请求定义、持续生成参数和结束时的大事件。使用[长流回环脚本](./05-stream-bench.md)和支持 Responses `tools` 的候选构建。所有数据均在本机临时实例中合成，脚本不调用真实模型，也不执行函数。

`--mode tools` 按下表顺序运行四组，每组使用独立网关进程。也可把模式名传给 `--mode` 单独运行。`--mode all` 仍只运行 Chat、文本 Responses 与启用用量观察的透传，`raw` 仍为独立对照。

| 模式 | 请求 | 首个增量默认大小 | 后续输出 |
|---|---|---:|---|
| `responses` | 原有纯文本 | 248 KiB | 文本序号与完成事件 |
| `tools-text` | 文本和一个函数定义 | 248 KiB | 与 `responses` 相同的上游文本和完成事件 |
| `tools-args` | 同一份函数定义 | 1 KiB | 每秒 5 个参数增量，每片 3 字节，末尾补齐 JSON 闭合符 |
| `tools-snapshot` | 同一份函数定义 | 1 KiB | 与 `tools-args` 相同的连续增量，最后一片把参数补至 63 KiB，含私有占位字段的上游终态为 248 KiB |

后三组均要求同一部署具有 `stream` 与 `tools` 能力。请求声明 `echo`，定义中的一个参数含 60 KiB 描述，工具选择为 `auto`，关闭并行调用。脚本在回环上游比对回源定义、选择、模型和流编号，在客户端检查工具摘要，拒绝泄露上游标识、原始描述或私有占位。每个参数对象只有一个字符串值。快照组的私有字段用于接近 256 KiB 上游单事件限制，经过投影的下游终态只含必要字段。

## 二、复现与停止

按[长流回环手册](./05-stream-bench.md)准备 Python、可用文件描述符和二进制。先确认能完成每组 8 路的快速流程。

```bash
python3 -B scripts/stream_bench.py --binary target/release/gatepine --mode tools --quick
```

以下命令在 Linux 上逐组进行两轮，每轮短增量持续 180 秒。完整批次至少需要 57 分钟。macOS 运行时去掉 `--stop-open-fds 400`。

```bash
mkdir -p work
for n in 32 128; do
  TOKIO_WORKER_THREADS=2 python3 -B scripts/stream_bench.py \
    --binary target/release/gatepine --mode tools --streams "$n" \
    --duration 180 --cycles 2 --idle 35 --stop-rss-mib 256 --stop-open-fds 400 \
    > "work/tools-$n.json" 2> "work/tools-$n.samples" || break
done
```

建议另跑 `--head-kib 1` 统一首个增量大小，或用 `--steady` 排除慢读、取消及换版。含参数输出的模式要求首个增量字节数加上每秒 15 字节、末尾 2 字节，不超过 63 KiB。以 180 秒为例，首个增量最多 60 KiB。配置不合法会在启动子进程前失败。若镜像内存或描述符不足，先降并发，保留原始失败摘要再单独复测。停止与资源清理沿用[长流脚本](./05-stream-bench.md)。

## 三、核对协议与资源

每个模式共用相同的中点换版、慢读与取消节奏。以默认混合负载 128 路为例，16 个客户端慢读，另 16 个在约三分之二处取消。取消后应剩 112 条活动流，网关须关闭相应上游连接，另 112 条完成流须各记一份输入 11、输出 7 的合成用量，结束后活动连接、请求和部署名额归零。取消不产生已知用量。每轮的 `traffic` 只计本轮，`llm` 为同进程累计。重点核对 `firstContentSamples`、`usageSamples` 和 `usageUnknown`。

函数的上游项与调用标识在所有连接间重复。客户端要求每条流获得独立的本地标识，开始、参数增量、参数完成、输出项完成与最终应答均能关联。逐个核对连续事件序号、索引、函数名、参数片段与三份完整参数快照。终态必须恰好一次，不能出现 Chat 的 `[DONE]`。取消流只检查已收到的合法前缀和连接释放。单轮 `responseTiming` 记录首个有效增量的 `firstContentMs` 和最终事件的 `terminalEventMs`，起点分别为上游开始发送首个内容块和发送终态剩余字节。计时包含本机调度、慢读和客户端校验，与网关从请求开始计算的延迟分开解读。

| 采样范围 | 核对项目 |
|---|---|
| `admitted` 至 `midpoint` | 比较文本两组的回源定义开销、头部大帧处理后及长期短帧阶段的驻留变化 |
| `toolAdded`、`head` | 仅函数输出组有 `toolAdded`，此时每条流已收到空参数的函数项，尚未发首个参数增量。随后再看首个增量全部送达后的 `head` |
| `beforeTerminal`、`partialTerminal` | 前者已读完短帧。函数输出组额外在两份完成快照已核对、上游仍扣留末段用量时采集后者，观察并发大事件占用 |
| `drained`、`idle` | 先查连接与计量，再比较同一进程不同轮次排空后的内存、文件描述符和[分配设置](./16-stream-memory.md) |

内存看三组独立读数。采样峰值可能遗漏瞬时分配，短轮次不能代替长稳测试。出现失败先看摘要的模式、轮次、错误与末个采样阶段，按同一模式和参数复测。

1. `rssMiB` 与 Linux `openFds` 仅取网关子进程，停止阈值只检查这两项。
2. `--mode tools` 中的四组和三个工具单项额外记录 `driverRssMiB`。它包括 Python 压测端、模拟上游、生成请求、暂存分片和核对快照的开销。
3. 在有明确内存限制的 Linux 容器中，若 `/proc/self/cgroup` 表明当前进程在可见层级顶端，且能读取 [cgroup v2 内存文件](https://docs.kernel.org/admin-guide/cgroup-v2.html#memory-interface-files)，相同采样点还会报告 `cgroupMiB` 与 `cgroupLimitMiB`，分别来自 `memory.current` 与 `memory.max`。该组总量包括所有进程及其子组的内存和其他计费页，与两进程 RSS 相加的口径不同。缺项时可在容器外另查 `docker stats --no-stream`，注明单独取样的时刻和统计口径。
