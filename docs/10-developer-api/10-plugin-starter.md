# 从独立目录开发 Rust 插件

> **对应代码**
> - `scripts/new-plugin.py` — 在新目录生成独立 Cargo 工程
> - `plugins/sdk/examples/starter/main.rs`、`plugins/sdk/examples/starter/company.rs` — 进程入口、能力声明与业务方法
> - `plugins/sdk/examples/starter/tests.rs`、`tests/test_plugin_starter.py` — 回调与生成器回归
> - `plugins/sdk/src/lib.rs`、`plugins/examples/src/bin/gatepine-plugin.rs` — SDK 和安装检查
>
> **维护提示** — 修改 SDK 入参、能力声明、并发时限或起步工程时，同步复验独立目录和工作区
> **最后验证** — 2027-01-01，macOS ARM64、Rust 1.97.1、Python 3.9.6 离线验证生成器、独立工程 4 项测试、Unix 套接字检查、默认拒绝、SIGTERM 和 SIGINT 退出。macOS ARM64 和 Linux x86_64 在独立目录运行 4 项测试，并完成第四节第 1 步网关联调。未接入真实身份源或资金系统

## 一、创建自己的工程

适合把普通 HTTP 的身份判断与用量结算交给同一个自建服务的团队。**这是非生产起步代码。** 两个业务方法默认返回 `NotConnected`，不会放行业务或确认结算。测试使用虚构请求，无需运行网关。

准备 Unix、支持 Rust 2024 版次的工具链和 Python 3.9 以上版本。Python 仅用于生成工程。下列命令从 GatePine 仓库根目录运行，使用临时目录演练。长期开发时将 `project` 指向已有父目录下的新路径。

```bash
umask 077
lab="$(mktemp -d /tmp/gp.XXXXXXXX)"
lab="$(cd "$lab" && pwd -P)"
project="$lab/team-plugin"
python3 -B scripts/new-plugin.py "$project"
cargo test --manifest-path "$project/Cargo.toml" --target-dir "$lab/build"
cargo build --locked --manifest-path "$project/Cargo.toml" --target-dir "$lab/build"
```

生成器只创建新目录，遇到已有目录、文件或同名链接会退出。首次 `cargo test` 生成项目自己的 `Cargo.lock`，应与工程一起保存。测试会在临时目录内创建私有套接字，若路径过长，可指定较短的绝对目录 `TMPDIR="$lab"` 后重试。

生成的 `Cargo.toml` 使用相对路径引用本地 `plugins/sdk`，SDK 自身引用同版本 `plugins/wire`。记录所用 GatePine 源码版本，移动工程或更换检出目录后核对 `path`。锁文件无法固定本地源码。构建完成后运行插件无需保留源码、Python 或 Cargo。

## 二、检查安装与退出

保持上面的终端环境，用同一个非特权账号编译并运行现有[只读检查程序](./07-plugin-check.md)。检查程序属于示例工作区，其构建需要 C 编译器。插件二进制只依赖 SDK 和 Tokio，不依赖示例里的 SQLite 账本。

```bash
cargo build --locked --manifest-path plugins/Cargo.toml --bin gatepine-plugin --target-dir "$lab/build"
mkdir -m 700 "$lab/run"
socket="$lab/run/team-v1.sock"
"$lab/build/debug/team-plugin" "$socket" &
plugin_pid=$!
for attempt in 1 2 3 4 5 6 7 8 9 10
do
  test -S "$socket" && break
  sleep 0.1
done
"$lab/build/debug/gatepine-plugin" info "$socket"
```

预期输出一行 JSON，`version=1`、`authorize=true`。核对 `capabilities` 中的 `credential=bearer`、`requiresConsumer=false`、`report=required`。检查不会执行认证或结算。没有输出时先看退出码和目录权限。路径须为绝对路径，末级目录必须真实存在，目录、套接字和插件进程的 UID 一致。异常退出遗留的同名套接字不会被覆盖，先确认旧进程状态。

未绑定网关的本机演练可直接正常停止。进程收到 SIGTERM 或 SIGINT 后停止接受新连接，等待已受理的调用结束，再清理自己创建的套接字。已绑定时先按[撤下步骤](../04-modules/04-extensions.md)切换策略和排空，再执行以下命令。

```bash
kill -TERM "$plugin_pid"
wait "$plugin_pid"
test ! -e "$socket"
```

## 三、接入业务服务

在新工程的 `src` 目录打开 `company.rs`。将服务客户端保存在 `Company` 中，在入口创建并复用。`main.rs` 负责必需报告、凭据检查、超时、信号与套接字。每个回调可与其他回调并行，禁止在异步执行线程上做阻塞 I/O。

| 方法 | 应实现的操作 | 故障处理 |
|---|---|---|
| `authenticate_and_reserve` | 在身份服务验证 `bearer`，按 `request_id` 持久记录账户、路由、配置版本与预留。完成后才返回 `Decision::Allow` | 未认证、禁止、超额分别返回 `Unauthorized`、`Forbidden`、`Limited`。依赖故障返回 `io::Error`，网关返回 503 |
| `settle` | `Finish` 没有 Bearer。按原请求 ID 查询预留，核对归属，按终态幂等结算或释放。持久化成功才返回 `Ok(())` | 暂时失败返回错误。网关最多投递 3 次，丢失确认可能重复投递，重启可能丢失事件。设置过期释放和独立对账 |

不要把令牌写入日志、异常、账本或测试快照。不要将 `usage=None` 当作真实的零用量。长流在结束时产生一次报告，取消可能为 499，预留期限应覆盖业务流时长。预留过期、依赖超时或确认丢失时，先检查已有终态。可参考[点数示例](./06-credits.md)的幂等和过期处理。

SDK 最多同时处理 64 条连接，每条连接共用 5 秒读写与处理时间。网关默认调用时限为 500 毫秒，起步工程为每次业务回调分配 200 毫秒。调整时给连接和序列化留余量。超时只取消可让出执行权的 Future，不能撤销外部已经提交的事务。为业务客户端单独限制并发、排队和连接时限，不要为每次调用创建无界后台任务。

只需认证时，将能力声明改为 `ReportMode::Disabled`，授权时拒绝 `report=true`，移除结算逻辑并关闭策略报告。只需已认证的调用方时，改用[内置调用方与计量示例](./04-plugins.md)的输入约定。同步更新测试，重新执行安装检查。

## 四、在隔离网关验证

按第二节重新启动插件。以 `GATEPINE_PLUGIN_DIR="$lab/run"` 启动独立网关，在测试配置的 `policies` 中加入下列策略，将 `team-access` 加入普通反向代理路由的 `policyIds`，预览后发布。**AI 路由禁止向插件转交 Bearer。** 每条路由最多绑定一个本机插件。

```json
{
  "id": "team-access",
  "plugin": {"id": "team-v1", "credential": "bearer", "report": true, "timeoutMs": 500}
}
```

1. 使用回环测试上游。缺失 Bearer 时网关直接返回 401。传入格式合法的虚构令牌时，未接入服务的默认实现应返回 503，两次均不回源。
2. 接入测试后端后，分别验证 401、403、429、依赖超时和放行。检查上游未收到业务 Bearer。用[插件指标](./04-plugins.md)核对 `team-v1` 的 `allowed`、`reportPending` 与 `reportAcknowledged`。
3. 保持一条流，另起新 ID 和新套接字再切换策略。已登记的旧流使用原请求 ID、配置版本和插件报告。分别核对正常结束、取消和重复回报的业务记录。占用归零后仍要核对账本。

第 1 步也可使用自动回归。保留第一节的 `lab` 目录和未修改的独立构建，回到网关仓库根目录。下列命令在另一个临时目录启动网关、示例插件与回环上游，不接触已部署实例。

```bash
cargo build --locked --bin gatepine
cargo build --locked --workspace --bins --manifest-path plugins/Cargo.toml
python3 -B scripts/plugin-smoke.py --starter "$lab/build/debug/team-plugin"
```

维护模板时，从仓库根目录运行以下命令，再在全新目录复验第一、二节。修改业务逻辑后，将默认拒绝用例替换成自己后端不可用时的断言，保留回报失败和取消测试。

```bash
python3 -B -m unittest discover -s tests -p test_plugin_starter.py
cargo test --locked --manifest-path plugins/Cargo.toml -p gatepine-plugin-sdk --example starter
```
