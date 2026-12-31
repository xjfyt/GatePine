# 在绑定路由前检查本机插件

> **对应代码**
> - `plugins/wire/src/lib.rs` — 独立的声明请求、应答和帧上限
> - `plugins/sdk/src/lib.rs` — 静态能力声明、请求分流和限时检查
> - `plugins/examples/src/bin/gatepine-plugin.rs` — 本机检查命令
> - `scripts/plugin-info-smoke.py` — 隔离插件和账本验证
>
> **维护提示** — 修改插件协议、目录权限、超时、声明字段或示例绑定时复核
> **最后验证** — 2027-01-01，macOS ARM64 插件工作区全目标 21 项测试通过，起步工程独立进程通过声明检查。既有独立进程检查覆盖三种示例和旧版认证插件。未连接实际身份源或收费系统

## 一、检查已启动的插件

在替换插件或首次绑定前，可以单独检查受信任插件进程是否能经本机 Unix 流套接字应答，并读取它声明的业务协议、输入要求和 SDK 限制。网关无需启动。SDK 从静态声明生成应答，既不调用业务回调，也不为检查创建授权、计量事件或积分预留。

先按[Rust 插件手册](./04-plugins.md)在专用目录启动示例，保留同一终端中的 `GATEPINE_PLUGIN_DIR`。在仓库根目录构建检查程序，以运行插件的同一非特权用户执行。

```bash
cargo build --locked --manifest-path plugins/Cargo.toml --bin gatepine-plugin
checker="$PWD/plugins/target/debug/gatepine-plugin"
"$checker" info "${GATEPINE_PLUGIN_DIR:?}/auth-v1.sock"
"$checker" info "${GATEPINE_PLUGIN_DIR:?}/meter-v1.sock"
```

只接受本机绝对路径。套接字须位于受控的真实目录，目录权限为 `0700`，最终目录与套接字均不得是符号链接。目录、套接字和监听进程的 UID 必须相同。显式指定已安装的插件，不要指向未知服务。不会扫描目录、读取网关配置或发送业务凭据。

成功时标准输出只有一行 JSON。以下为计量示例，换行仅方便阅读。

```json
{
  "version": 1,
  "maxFrameBytes": 16384,
  "maxConcurrent": 64,
  "deadlineMs": 5000,
  "authorize": true,
  "capabilities": {
    "credential": "none",
    "requiresConsumer": true,
    "report": "required"
  }
}
```

| 示例 | `credential` | `requiresConsumer` | `report` | 应核对的策略 |
|---|---|---|---|---|
| `gatepine-auth` | `bearer` | `false` | `disabled` | 显式允许转交业务 Bearer，关闭报告 |
| `gatepine-meter` | `none` | `true` | `required` | 内置调用方认证先成功，不转交令牌，启用报告 |
| [`gatepine-credits`](./06-credits.md) | `none` | `true` | `required` | 同上，还需单独核对账本绑定的调用方和预留时间 |
| [独立起步工程](./10-plugin-starter.md) | `bearer` | `false` | `required` | 普通 HTTP 转交业务 Bearer 并启用报告。默认业务方法未接入，检查通过仍会拒绝放行 |

退出 0 只说明当时该进程应答且声明符合本版格式。检查不会验证插件身份、策略实际匹配、外部身份源、账本可写性或收费结果。计量与点数插件可能作出相同声明，仍须核对安装清单和进程。换版时另按[网关侧排空步骤](../04-modules/04-extensions.md)核对旧插件授权、报告和对账情况。

## 二、失败与回退

连接、写请求、读应答共用 500 毫秒时限，在本机目录与套接字文件检查完成后开始。只发一次请求，不重试，也不回退到模拟授权。检查会短暂占用一个插件连接，繁忙时可能超时。不要每个请求都检查。

| 退出码 | 含义 | 后续操作 |
|---|---|---|
| 0 | 取得兼容声明 | 按实际业务核对配置和联调结果 |
| 2 | 命令参数错误 | 使用 `gatepine-plugin info <绝对套接字路径>` |
| 3 | 路径、权限、对端或连接不可用 | 核对插件状态、目录权限和运行用户 |
| 4 | 超时 | 低负载时复测，检查插件并发和事件循环 |
| 5 | 未取得兼容声明 | 可能是旧版、未声明能力、主动断开、帧错误或版本不符。核对安装版本和 SDK 声明 |

失败时标准输出为空，标准错误只给出固定分类，不回显路径、对端原文或系统错误。旧版 SDK 不理解新请求时会关闭连接，仍可按原业务协议工作。保持旧绑定直到新插件完成核对。回退时可以停用检查步骤，保留原有业务检查。

## 三、让自建插件应答

在现有 `impl Plugin` 内声明关联常量。示例要求内置调用方且必须接收完成事件。授权和完成回调仍需按业务规则自行校验。

```rust
use gatepine_plugin_sdk::{Capabilities, Credential, ReportMode};

// 放入 impl Plugin for MyPlugin 的常量部分。
const CAPABILITIES: Option<Capabilities> = Some(Capabilities {
    credential: Credential::None,
    requires_consumer: true,
    report: ReportMode::Required,
});
```

默认 `CAPABILITIES = None`，不声明的插件保持原有调用方式，收到检查请求时关闭连接。只有精确匹配支持的字段时才选择声明。`credential` 表示期望的网关凭据配置，取 `none` 或 `bearer`。`requiresConsumer` 表示是否必须同时提供内置调用方策略 ID 与调用方 ID。`report` 取 `disabled`、`optional` 或 `required`，分别要求关闭、允许两种取值或要求开启报告。支持报告的实现必须提供 `finish` 回调。

自建 Rust 运维工具可在启用网络与定时器的 Tokio 运行时调用 `gatepine_plugin_sdk::describe(path).await`，获得 `std::io::Result<Description>`。检查规则与命令行相同。仅记录错误类别，避免把本机路径或系统诊断原文发给用户。

## 四、独立协议和复验

检查使用一次独立连接，沿用[业务帧长度限制和字节序](./04-plugins.md)。请求为以下 UTF-8 JSON 对象，不带业务请求标识。

```json
{"kind":"describe","version":1}
```

应答仅含第一节的必填字段。应答及其 `capabilities` 必须是 JSON 对象，枚举值必须是区分大小写的字符串。双方拒绝未知和重复字段。检查客户端要求业务协议 `version=1`、单帧上限 `maxFrameBytes=16384`、`authorize=true` 和正整数并发数与时限。SDK 报告的并发与时限覆盖包括检查在内的连接处理，独立于网关授权超时和报告队列容量。原业务 `Request` 仍只有 `authorize` 和 `finish` 两种变体，原 `Reply` 不变。

从仓库根目录复验。隔离脚本在临时目录运行三种插件，核对检查前后的业务数据，模拟旧插件断开、错误应答和超时。无须运行网关、申请模型凭据或连接外部服务。

```bash
cargo test --locked --manifest-path plugins/Cargo.toml --workspace
cargo build --locked --manifest-path plugins/Cargo.toml -p gatepine-plugin-examples
python3 -B scripts/plugin-info-smoke.py --plugin-dir plugins/target/debug
```
