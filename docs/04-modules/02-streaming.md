# 模型长流的缓冲、结束与计量

> **对应代码**
> - `src/ai.rs`、`src/ai/request.rs` — 准入、输入上限和部署切换
> - `src/ai/adapters/sse.rs`、`src/ai/responses/events.rs` — 按需解码和事件投影
> - `src/ai/adapters/anthropic.rs`、`src/ai/adapters/gemini.rs` — 供应商事件状态
> - `src/llm.rs`、`src/llm/usage.rs` — 数字用量、首帧和普通代理的可选观察器
> - `src/web.rs`、`src/proxy/guarded.rs` — 完成、取消和上游空闲超时
>
> **维护提示** — 修改模型请求预算、SSE 分帧、工具参数、错误处理或计量口径时同步核对
> **最后验证** — 2027-01-01（macOS ARM64 静态核对。运行结果与负载环境另见[工程进度](../../PROGRESS.md)）

## 一、先选转发方式

只需原样转发供应商 SSE 时使用普通 `proxy`。需要统一模型别名、授权、部署选择或协议转换时使用 `ai`。调用方按[模型调用契约](../10-developer-api/03-ai-api.md)读取终止事件，切勿把 HTTP 200 当作一次完整生成。

| 场景 | 在途期间保留的内容 | 遇到上限 |
|---|---|---|
| 普通代理 | 随下游读取转发上游数据帧 | 遵守路由和服务自身限制，不使用 AI 的事件预算 |
| 普通代理并启用服务 `llm` | 最多 128 个响应同时观察。只解析未压缩的 JSON 或 SSE，每个文档或事件至多 64 KiB，观察一条流至多 8 MiB | 放弃该响应的用量观察并释放名额，继续转发。没有样本时用量未知 |
| AI 对话和 Responses | 一次解析一个上游事件，保留当前未读分片、协议状态和必要的计量值。已输出的正文和工具参数不会拼回完整对话 | 单事件超限、协议错误和意外断流会中断响应，不补发成功标记，不重试已经开始的流 |

## 二、预算与背压

### 1、输入和协议限制

在读取推理正文前检查实例并发名额。默认 32，可通过 `GATEPINE_AI_MAX_INFLIGHT` 设为 1 至 1024。名额覆盖模型调用、响应传输直至完成或取消。部署与服务还有独立限制，见[AI 网关配置](../03-config/03-ai-gateway.md)。

| 输入 | 字节预算 | 时间预算 | JSON 结构预算 |
|---|---|---|---|
| AI 推理请求 | 2 MiB | 读取正文 15 秒 | 65,536 |
| AI 非流式上游响应 | 8 MiB | 收到响应头后 120 秒 | 262,144 |
| AI 流式上游事件 | 256 KiB，字段名、注释与行结束符也计入，CRLF 按一个分隔符计 | 每次拉取下一条可输出事件或结束标记 120 秒 | 16,384 |

结构预算统计 JSON 字符串外的左花括号、左方括号和逗号，另受 JSON 解析器的嵌套深度限制。字节预算控制输入量，解码期间还会短暂持有 JSON 对象树和编码输出。例如 Responses 的终态对象可能再次包含整篇正文，即使每个增量很小，终态也必须符合单事件上限。

持续输出的流可以超过两分钟。仅有注释、供应商心跳或被过滤的隐藏增量时，等待有效输出的计时继续。服务 `responseIdleMs` 还可限制等待上游正文的空闲时间，二者分别判断。收到首个事件后长时间没有正文时，先核对上游是否只发送心跳，再检查服务空闲限制和中间代理的缓冲设置。

### 2、慢读与偶发大事件

适配器按下游拉取解码，不为每条流另建生产队列。下游暂停拉取时，适配器不会在后台把后续事件解码成积压的 JSON。网络协议栈、TLS、HTTP 流量控制和传输缓冲仍会占用内存。

行与已拼接的 `data` 共用一个缓冲区。完成一次事件处理后，解析器只复用不超过 8 KiB 的工作容量。普通代理的 SSE 观察器也在事件间回收大缓冲。一次读取含有多个事件时，适配器通常共享未读区段，跨过 8 KiB 门槛后单独保留小尾段，避免它在下游等待期间引用整块大分片。

8 KiB 只说明事件之间保留的解析容量。还在接收的单个大事件、被下游持有的输出帧和未读的网络分片另计。高并发下应分开测量慢首包、长正文和慢读，调大实例并发前先检查空闲、峰值与排空后的 RSS、活动流、连接和文件描述符。

## 三、结束条件和用量

客户端以 SSE 空行分隔事件。解析器兼容开头的 UTF-8 BOM、跨分片字符、CR、LF、CRLF、注释和多行 `data`。到达 EOF 时，不把缺少空行的半个事件交给业务层。规则依据 [WHATWG Server-sent events](https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation)。

| 上游协议 | 对外结束条件 | 容易误判的情况 |
|---|---|---|
| OpenAI 兼容 Chat | 已输出至少一个有效分块，收到上游 `[DONE]` 后输出 `[DONE]` | 角色声明、空增量和 `finish_reason` 不等同于终止标记 |
| Anthropic Messages | 在内容块闭合后接收一条或多条 `message_delta`，收到 `message_stop` 后输出一次结束原因和 `[DONE]` | 用量为累计值，保留最后有效报告。允许穿插 `ping`，不累加多次报告 |
| Gemini 流式生成 | 已有候选结束原因或提示被拦截，后续完整事件读完且上游正常 EOF，输出 `[DONE]` | 无终态的 EOF 和未闭合事件均属中断 |
| OpenAI Responses | 保留具名事件。以 `response.completed` 或 `response.incomplete` 确认终态，无 `[DONE]` | `response.output_text.done` 仅结束一个文本部分。`incomplete` 表示存在终态但输出未完成 |

首个非空响应数据帧可能只有角色。适配器另行标记首个非空正文或工具参数增量的时间，按 `firstContentSamples` 和 `firstContentMs` 查看。仅工具名、心跳、隐藏推理、拒绝说明、为 Anthropic 空工具调用补出的 `{}` 和终态快照都不触发正文标记。统计状态只保留时间与数字用量。流中断、取消或没有可读取的上游报告时，不能推断用量为零。

协议核对范围为 2027-01-01 可访问的 [Claude Messages 流式事件](https://platform.claude.com/docs/en/build-with-claude/streaming)、[OpenAI Chat 与 Responses](https://developers.openai.com/api/docs/guides/streaming-responses) 和 [Gemini generateContent](https://ai.google.dev/api/generate-content)。表格描述 GatePine 支持的子集，商业账号和具体模型的兼容性需逐项联调。

## 四、回归与定位

在仓库根目录运行以下用例，先按[构建说明](../../README.md#二在本机运行)准备嵌入控制台和已锁定的依赖。

```bash
cargo test --locked ai::adapters
cargo test --locked ai::responses
cargo test --locked llm::
```

1. 检查跨字节分片、多行拼接、隐藏事件、工具参数分片、重复报告和缺失终态。确认上游错误没有映射为正常 EOF。
2. 先发送单次接近上限的大事件，再持续数分钟发送短事件。额外覆盖只读首帧、慢读、主动断开和发布新版本。逐条核对结束标记、用量和活动请求数是否归零。
3. 将相同并发、相同时间的普通透传、启用观察的透传和适配器放在独立批次比较。区分工作容量已释放、分配器仍保有内存以及活动请求确实没有释放三种情况。测试环境、持续时间与阈值按[性能手册](../05-maintenance/04-performance.md)记录。
