# 长时间 SSE 回环验收

> **对应代码**
> - `scripts/stream_bench.py` — 独立网关、上游替身、并发客户端及进程采样
> - `scripts/bench.py` — RSS 与文件描述符读取
> - `scripts/smoke.py` — 管理端会话和临时回环证书
> - `src/proxy/client.rs` — 回源信任根、服务端名称与连接池
> - `src/ai/validation.rs` — 模型目标的地址与服务名约束
> - `tests/test_stream_bench.py` — 分帧、计量、失败条件与可选二进制回归
>
> **维护提示** — 调整事件上限、流式适配、被动计量、发布或指标口径时同步检查
> **最后验证** — 2027-01-01，macOS ARM64 本地回环验证三组默认模式、换版与稳态多轮、Chat 同进程 7 轮和 RSS 阈值退出。另用 128 路、每轮 2 秒、同进程 2 轮分别复核两种透传的字节、取消、换版和首尾时间。上游 TLS 夹具在 Python 3.9、3.12 和 3.14 分别完成单连接 IP 证书与 HTTP/1.1 协商测试。Linux x86_64 实例通过 46 项测试，macOS ARM64 实例通过 45 项并跳过一项 Linux 专用检查。其他环境与时长以[工程进度](../../PROGRESS.md)为准

## 一、准备独立实例

该脚本只连接本机回环地址。每种模式单独启动指定的二进制，生成临时数据目录、账号和随机客户端密钥。网关进程不继承宿主的 `GATEPINE_*` 配置。无需外网、管理员权限、真实模型账号或第三方 Python 包。不要指定生产实例的数据目录或向服务商发起压测。使用 Python 3.9 及以上版本，Linux 需能读取自己的子进程 `/proc`。macOS 通过 `ps` 读取 RSS，不报告描述符数。128 路建议每个进程至少有 1024 个可用描述符。超过 128 路时先核对[并发容量、停止条件与已知失败样本](./20-stream-scale.md)。

先按[性能手册](./04-performance.md)准备候选二进制。把下面命令中的二进制路径换成待测文件。快速检查默认每组 8 条流、持续短帧 2 秒，只验证测试流程。

```bash
python3 -B scripts/stream_bench.py --quick --binary target/release/gatepine
```

完整样本建议分别跑 32 与 128 路。三组串行，每组以全部客户端收到首帧正文为短帧计时起点。默认每组持续 180 秒，另需启动、等待和排空时间。以下命令把摘要和采样点写到仓库忽略的本地工作区。

```bash
mkdir -p work
for n in 32 128; do
  TOKIO_WORKER_THREADS=2 python3 -B scripts/stream_bench.py \
    --binary target/release/gatepine --mode all --streams "$n" --duration 180 \
    --idle 35 > "work/stream-$n.json" 2> "work/stream-$n.samples" || break
done
```

## 二、三组默认流量和独立透传对照

| 模式 | 入口 | 首次正文大小 | 逐流检查 |
|---|---|---|---|
| `chat` | OpenAI 兼容 Chat，经 AI 路由 | 248 KiB | 改写后的别名、顺序和正文、用量和唯一的 `[DONE]` |
| `responses` | 无状态文本 Responses，经 AI 路由 | 248 KiB | 事件名、连续序号、正文、别名和 `response.completed` 用量 |
| `passthrough` | 普通 HTTP 反代，服务启用 `llm` | 60 KiB | 请求正文和响应事件逐字节比对，包括注释、换行、用量和结束符 |
| `raw` | 普通 HTTP 反代，服务关闭 `llm` | 60 KiB | 与 `passthrough` 逐字节检查相同，采样期间不应出现模型或部署指标 |

表中为正文大小，另有 JSON 和 SSE 开销。在基线版本中，转换单事件不超过 256 KiB，透传观察器单事件不超过 64 KiB、全流不超过 8 MiB，最多同时观察 128 条。此处选择各自可完整取数的范围。两种透传都限制首段正文为 1 至 63 KiB，单独运行 Chat 或 Responses 可设为 1 至 255 KiB。三组默认流量的资源值不可当成相同字节量对照。若要统一首段正文大小可传 `--head-kib 60`。比较大帧的影响时，对同一模式另跑一组 `--head-kib 1`。

1. 起始帧前先等所有请求到达上游，记录尚无响应正文的资源基线。首帧跨多个 HTTP 块，分开 UTF-8 字符及行尾。部分客户端延迟读取并缩小接收窗口。该场景包含慢读，不能单凭延迟认定内核写缓冲已饱和。
2. 每条流每秒约 5 个短增量。客户端逐个核对流编号与序号，定期读取心跳。中点发布新配置，以独立 GET 确认新规则已生效，原流继续。约三分之二时每 8 条有 1 条主动断开，必须看到网关活动请求下降、已占用的部署名额释放且上游连接关闭。末端先等所有存活客户端确认正文，然后将用量拆为多个 HTTP 块和多行 SSE 数据。
3. 完成流的固定测试用量为输入 11、输出 7。`raw` 只核对这些数据原样到达，其余三组还核对网关模型计量。取消计为错误，不计成功用量。启用换版时网关总请求每轮另含 1 次探针。新构建若返回流分类或首个有效内容指标，会逐项检查。128 路及以内的普通模式可用缺少部分可选字段的旧版对照。更大并发的 AI 模式严格核对每路结果。各组结束都核对回源次数、最终版本、活动请求与数据面连接归零。短测与长测执行相同的正确性检查。
4. 常规 `--streams` 范围为 1 至 128，默认 32。仅显式选择 `chat`、`responses` 或 `raw` 时可增加到 512。AI 模式按并发数显式设置部署和网关 AI 上限。`--duration` 为 2 至 3600 的整数秒，不能与 `--quick` 同用。`--steady` 关闭慢读、换版和取消，便于按相同流数核对时长影响。`--idle` 为 0 至 120 秒，默认 2 秒，起点为最终请求计数对齐且连接排空。上游使用 `Connection: close`，不把长时间保留的空闲连接误算成活动流。

### 1、分离普通转发和被动用量观察

`--mode all` 保持原来的三组顺序。额外的 `raw` 只在显式指定时运行。下列命令在同一构建上做两次独立试验，使用相同的请求、上游 SSE 字节、慢读、取消和换版节奏。除临时端口外，两份服务配置仅有 `llm` 不同。建议交换先后顺序再复测。

```bash
mkdir -p work
for mode in raw passthrough; do
  TOKIO_WORKER_THREADS=2 python3 -B scripts/stream_bench.py \
    --binary target/release/gatepine --mode "$mode" --streams 128 \
    --head-kib 60 --duration 180 --idle 35 \
    > "work/stream-$mode.json" 2> "work/stream-$mode.samples" || break
done
```

先核对两组 `traffic` 和逐轮完成、取消数量相同。128 路默认混合负载中有 16 个慢读客户端、16 条取消，112 条读到结束符。两组都按活动请求和数据面连接核对 128、112、0 三个阶段。`raw` 的网关指标中应始终没有 `llm` 和 `ai`，摘要行的 `llm` 为 `null`。`passthrough` 保留模型用量核对。对照 `admitted`、`partialHead`、`head`、`midpoint` 与 `idle` 的 RSS 和 Linux 描述符，留意接收大帧和排空后的差异。分配器保留、进程启动和调度波动都会影响两组差值。

两组的 `proxyTiming` 分别记录本轮每条流读到首个正文字节的耗时 `firstByteMs`，以及完成流读完 `[DONE]` 末尾换行的耗时 `terminalByteMs`。各列包含样本数、中位数与最大值，起点分别为回环上游开始发送首块和包含结束符的末块。时间包含本机调度、批量发送和慢读等待，排除了响应头等待与短帧持续时间，不适合推算模型推理延迟。

单独评估 Responses 函数时，参考[函数参数长流对照](./17-stream-tools.md)。该组测量大定义、持续参数增量及大型终态的额外开销，仅在显式选择时运行。

### 2、保持首段线上的字节数相同

仅在单独选择 `raw` 或 `passthrough` 时指定 `--proxy-head`。默认样本由“松”和字母填充。选 `utf8` 重复中文和多字节表情，选 `escaped` 重复含引号、反斜杠和换行的文本。选 `unicode` 使用与 `utf8` 相同的词句，把中文和表情编码成 JSON 的 ASCII 转义序列，并在一对代理项中间切开网络分片。完整片段后的余数由 ASCII 字母补齐。摘要的 `parameters.proxy_head` 记录显式选择的样本名，使用默认样本时省略。

`--head-kib` 控制首帧 JSON 字符串转义后的内容字节数，不计两端引号、外围字段与 SSE 行分隔符。解码后的字符串长度可不同。比较两种代理时使用相同的轮次、大小和样本。逐帧校验原样转发，另按模式核对观察到的计量。下面的短测只查验样本生成和转发，正式负载沿用上一节的时长与并发。

```bash
for pattern in utf8 escaped unicode
do
  for mode in raw passthrough
  do
    python3 -B scripts/stream_bench.py --binary "$GATEPINE_TEST_BINARY" \
      --quick --mode "$mode" --proxy-head "$pattern" --head-kib 63
  done
done
```

三分钟双轮、重复启停与内存分配器的影响见[128 路分片用量观察对照](./19-observation.md)。

### 3、只为模型上游启用 HTTPS

默认两段连接均为明文 HTTP/1.1。加 `--upstream-tls` 后，只有网关到模拟上游的一段使用 HTTPS。网关入口和管理端仍在回环地址使用明文。各模式、轮次、并发上限和停止线保持原值。先用短测确认环境。

```bash
python3 -B scripts/stream_bench.py --binary target/release/gatepine \
  --quick --mode chat --head-kib 1 --upstream-tls
```

执行机需有可调用的 `openssl`，Python 的 `ssl` 需支持 SNI 检查和 ALPN。每种模式单独签发临时 CA 和服务端证书。脚本将证书装入上游的 TLS 上下文，在启动网关前删除签发目录和私钥文件，仅把测试 CA 文件路径通过 `GATEPINE_UPSTREAM_CA` 传给本次网关子进程。模型服务禁止设置 `serverName`，因此所有模式都在证书的 IP 类型备用名称中写入 `127.0.0.1`。网关只连接这个地址，按常规流程校验信任链和 IP，无需域名解析或修改系统信任库。

启用时摘要中有 `parameters.upstream_tls=true`。每轮的 `upstreamTls` 包含协商结果 `alpn`、握手数 `handshakes`、各 TLS 版本的计数 `versions` 和全量准入时网关的连接池注册键数 `registeredPoolKeys`。每条流必须来自回环，协商 TLS 1.2 或 1.3 和 `http/1.1`，请求行及 `Host` 必须与本轮服务相符。IP 回源不发送域名 SNI，上游收到域名会拒绝握手。握手数和版本计数之和都应等于本轮并发。注册键数至少为 1，不能据此推算空闲连接数或会话复用率。默认明文输出省略这些额外字段。

若签发失败、协商或校验失败、上游请求不符或排空超时，脚本会返回非零并清理临时实例。先核对 `openssl`、Python 的 TLS 支持、机器时间以及待测构建对上游 CA 和 `upstreamPools` 指标的支持。没有自动降级。该流程未覆盖客户端 HTTPS、HTTP/2 或公网证书链。大并发复测见[明文与 HTTPS 对照](./20-stream-scale.md)。

## 三、同一进程反复建流和排空

用 `--cycles` 指定每种模式的轮数，范围为 1 至 20，默认 1。可先用短轮次重复触发大帧分配，随后在相同条件下拉长每轮输出时间。示例为单一模式的 8 轮、每轮 128 路和约 30 秒短帧，空闲期 35 秒，总时长约 9 分钟。

```bash
mkdir -p work
TOKIO_WORKER_THREADS=2 python3 -B scripts/stream_bench.py \
  --binary target/release/gatepine --mode responses --streams 128 \
  --cycles 8 --duration 30 --idle 35 \
  > work/stream-cycles.json 2> work/stream-cycles.samples
```

同一模式始终保留网关进程、临时数据目录、数据面监听端口及上游地址，避免目的地增长混入内存变化。每轮复用同一逻辑路由和部署。初始发布一次，首轮中点加入探针路由，后续每轮中点交替变更探针的重定向地址并核对新请求。轮次为 `k` 时结束版本应为 `1 + k`。加 `--steady` 后只做初始发布，结束版本始终为 1。不同模式之间重新启动进程。单模式超过 8 小时时脚本在轮间按需重新登录临时管理账号。

每条流独占客户端与上游 HTTP/1.1 连接，上游要求关闭连接，完成后客户端也关闭。各轮可以复用网关工作线程及连接池对象，测试聚焦流、失效连接、配置和工作内存的释放。长时间保留空闲套接字的成本另按[连接池验收](./04-performance.md)核对。压测端逐个校验并释放事件，仅保留当轮共享的首帧样本与各轮数字摘要。正文流量按客户端提交的 JSON 和实际读到的 SSE 事件统计，包含心跳与结束符，不含 HTTP 头、分块编码、TLS 握手和记录开销。每轮排空后核对网关的进程累计字节。启用模型计量的三组还会核对 `llm` 累计字节，探针响应正文只计入网关。

多轮输出的 `runs` 按模式和轮次排列。每行的 `cycle` 从 1 开始，`traffic.bytesIn`、`traffic.bytesOut`、完成和取消数只指本轮。除 `raw` 外，`llm` 为进程累计，峰值并发仍等于单轮流数。以 8 路、2 轮默认混合负载为例，第二行应有 7 条完成、1 条取消，累计 16 次模型请求、14 份用量和 2 次取消。每轮基线、排空及空闲末端均要求活动流和连接归零。Linux 可用 `--stop-open-fds` 另设采样描述符上限，范围为 1 至 1048576，默认只记录。管理端采样连接也可能占用描述符，设置时给正常并发留出余量。

每个成功跑完的模式另有一行 `summaries`。先对照 `idleRssMiB`、`idleOpenFds` 的逐轮末值，再对照峰值和短帧阶段。非 Linux 的描述符序列为 `null`。首轮作为预热，至少 7 轮时 `postWarmup` 分别列出随后最早 3 轮与最后 3 轮的中位数及后者减前者的差。更短的测试只给逐轮值，`postWarmup` 为 `null`。持续抬升需要在相同负载下重复验证，并分别用 `--steady` 和 `--head-kib 1` 对照换版、取消与大帧影响。单轮高位、三轮中位数持平及样本全部通过都无法单独判定是否存在泄漏。

## 四、如何判断结果

Linux 若可读取进程计数，每次采样还包含下列可选字段。缺少某个读数时省略该字段，不补零。两项仅用于诊断，不改变原始停止条件。

- `processCpuSeconds` 为网关从启动起的累计 CPU 秒数。依据[进程 stat](https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html)第 14、15 项的用户态和内核态时钟计数，除以每秒时钟次数。可在同一进程内用空闲末次值减去准入时的值，比较相同请求数、时长和样本下消耗的 CPU 时间。它不包括压测进程或子进程。
- `processHighWaterMiB` 取自[进程 status](https://man7.org/linux/man-pages/man5/proc_pid_status.5.html) 的 `VmHWM`。它是该进程自启动以来内核记录的近似高水位，多轮之间不会重置。与定时采到的 `rssMiB` 峰值和整个容器内存分别记录。

重复大事件后进程驻留偏高时，记录相同构建与工作线程数，在隔离环境按[长流内存排查手册](./16-stream-memory.md)对照系统默认和固定映射阈值。

标准输出为 JSON，包含构建的 SHA-256、版本、平台、并发、实际时间、预期取消与各阶段快照。标准错误为逐行采样，`elapsedSeconds` 自当前轮次开始，`modeElapsedSeconds` 自当前模式开始。`rssMiB` 与 Linux 的 `openFds` 只取 GatePine 子进程。`active` 对应网关活动请求，`activeStreams` 仅在提供该字段时出现。采样点的 `bytesIn`、`bytesOut` 为网关进程累计值。部分旧版在流结束后才统计正文字节，需以 `idle` 的最终值核对。采样存在间隔，瞬时高峰可能落在采样点之间。压测端和网关共用宿主机，该结果用于稳定性与生命周期验证，不衡量极限吞吐。

优先检查退出码为 0、`ok` 为真和每组实际采样。对照同平台、同工作线程、同上限、同负载下两个二进制，需要分别保存两次摘要。RSS 包含分配器保留页。一次下降不能排除泄漏，一次高位也不能证明泄漏。核对文件描述符、活跃流及相同条件下多轮趋势，再决定是否分析堆分配。24 和 72 小时长稳另按[原手册](./04-performance.md)执行。

| 阶段 | 采样时机 |
|---|---|
| `baseline`、`admitted` | 配置已发布但无流，以及所有请求到达上游但未发送正文 |
| `partialHead`、`head` | 上游保留首帧最后 8 字节时，以及所有客户端读完首帧时。仅后者确认首帧已被网关处理完毕 |
| `midpoint`、`beforeCancel` | 换版前、取消前，保持初始并发，可以检查大帧缓冲是否仍占用内存 |
| `afterCancel`、`beforeTerminal` | 取消后的连接数与用量终态下发前的剩余活跃流 |
| `drained`、`idle` | 活动请求和连接归零时，以及指定空闲窗口的末端 |

发生协议不一致、计量或排空失败、超过采样阈值时，脚本结束本批并返回非零。超过 128 路时额外核对压测进程内存和 Linux 两进程的高水位，见[容量复核](./20-stream-scale.md)。默认网关采样 RSS 超过 256 MiB 即停止，可用 `--stop-rss-mib` 设置其他正整数上限，仍建议用容器单独约束资源。若失败，先检查摘要中的 `error`、`mode` 和最后阶段，再用同一 `--mode` 单独重跑。收到 SIGINT 或 SIGTERM 时脚本会尝试关闭流和子进程并移除临时目录。强制结束宿主机或 SIGKILL 时不保证清理。
