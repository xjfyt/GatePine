# 用 Rust 编写、安装和验证本机插件

> **对应代码**
> - `plugins/wire/src/lib.rs` — 网关与插件共用的消息模型和帧读写
> - `plugins/sdk/src/lib.rs` — Rust 插件接口、并发限制与套接字生命周期
> - `plugins/examples/src/bin/gatepine-auth.rs` — 独立 Bearer 验证
> - `plugins/examples/src/bin/gatepine-meter.rs` — 单次完成事件去重和持久化
> - `src/runtime.rs`、`src/plugins/observations.rs`、`src/admin.rs` — 网关侧换版、授权、报告占用和查询接口
> - `scripts/plugin-smoke.py` — 两个真实插件进程、网关和回环上游的联调
>
> **维护提示** — 调整协议版本、默认权限、报告可靠性、按 ID 观测或网关超时时同步核对示例
> **最后验证** — 2027-01-01，macOS ARM64 与 Linux x86_64 回环通过 8 项插件换版检查，覆盖撤下、重新添加同名插件、迟到授权、原绑定报告重试与 SSE 取消。macOS ARM64 验证独立起步工程的生成、编译和能力检查。以下示例不涉及真实身份源或资金结算

## 一、选用哪个示例

网关与插件由不同进程运行。默认不需要编译插件。绑定配置、启用条件和网关侧故障处理见[本机扩展](../04-modules/04-extensions.md)。首次接入先用隔离的回环站点和临时业务凭据。以下示例分别绑定到不同路由。

| 示例 | 输入 | 行为 |
|---|---|---|
| `gatepine-auth` | 明示允许转交的业务 Bearer | 校验一个由插件进程持有的演示令牌。可以把校验逻辑换成自己的身份服务调用 |
| `gatepine-meter` | 内置策略认证后的调用方 ID 与完成事件 | 每个网关请求 ID 只记录一条终态。不会向用户扣费，不需要接收业务密钥 |
| [`gatepine-credits`](./06-credits.md) | 内置策略的一个调用方和 HTTP 终态 | 演示本地请求点数的预留、释放和幂等结算。只适用于按 HTTP 状态结算的教学场景 |

## 二、构建和安装

支持本机[只读能力检查](./07-plugin-check.md)的插件，可以在绑定路由前先核对协议、凭据与报告要求。普通调用和完成事件继续使用原 v1 协议。

容器环境先看[独立 Compose 演练](../06-build/02-plugins.md)，认证和计量插件使用专用套接字卷，不需要在默认网关镜像内安装编译工具。

使用 Unix 系统、Rust 2024 版次工具链和 C 编译器。下列命令从仓库根目录执行。示例用同一非特权账号运行插件与网关。套接字和数据库分别使用权限为 `0700` 的专用目录，最后一级不能为符号链接。SDK 校验客户端 UID 与套接字目录的属主。路径含 `<id>.sock` 的总字节数在 macOS 建议不超过 103，在 Linux 不超过 107。跨容器部署时，可将同一套接字目录单独挂载给双方，数据库留在计量进程一侧。

```bash
cargo build --release --locked --manifest-path plugins/Cargo.toml -p gatepine-plugin-examples
umask 077
base="$(mktemp -d /tmp/gp.XXXXXXXX)"
base="$(cd "$base" && pwd -P)"
mkdir "$base/bin" "$base/run" "$base/state"
install -m 700 plugins/target/release/gatepine-auth "$base/bin/"
install -m 700 plugins/target/release/gatepine-meter "$base/bin/"
```

用凭据管理工具向当前测试会话提供 `GATEPINE_DEMO_BEARER`，长度 16 至 2048 字节，限无空格的可见 ASCII。演示令牌单独传给认证进程。计量进程只使用本地数据库。生产环境应使用独立的持久目录和进程管理器，避免把测试目录当作账本。更换目录后需要同步插件参数与网关运行环境。

```bash
: "${GATEPINE_DEMO_BEARER:?请先注入临时业务令牌}"
GATEPINE_DEMO_BEARER="$GATEPINE_DEMO_BEARER" "$base/bin/gatepine-auth" "$base/run/auth-v1.sock" &
auth_pid=$!
unset GATEPINE_DEMO_BEARER
"$base/bin/gatepine-meter" "$base/run/meter-v1.sock" "$base/state/usage.sqlite" &
meter_pid=$!
export GATEPINE_PLUGIN_DIR="$base/run"
```

以该环境启动隔离网关。另向网关注入名称为 `GATEPINE_KEY_TEAM` 的测试调用方凭据。确认两个进程均在运行且套接字存在后，在配置草案的 `policies` 中加入以下元素。引用环境变量名即可，不要将凭据值写进 JSON。

```json
[
  {
    "id": "check-business-login",
    "plugin": {"id": "auth-v1", "credential": "bearer", "timeoutMs": 500}
  },
  {
    "id": "measure-team",
    "consumers": [{"id": "team", "keyEnvs": ["GATEPINE_KEY_TEAM"]}],
    "plugin": {"id": "meter-v1", "report": true, "timeoutMs": 500}
  }
]
```

1. 将第一条策略绑定到一个普通反向代理。用测试客户端分别提供缺失、错误和有效的业务 Bearer。前两种请求应收到 401，最后一种正常转发。用仅检查请求头是否存在的测试上游确认没有收到该 Bearer。
2. 将第二条策略绑定到另一个普通反向代理或已配置的 AI 路由。使用调用方业务密钥发起请求，等响应完整结束再查看计量结果。网关内部的节点切换沿用同一请求 ID，客户端重发会产生新请求 ID。
3. 执行下列查询。示例中不打印业务密钥或请求正文。只收到普通 HTTP 响应时一般没有 Token 数量。取消、超时和供应商漏报均不能推断为零。

```bash
sqlite3 -readonly "$base/state/usage.sqlite" \
  'SELECT request_id, route, consumer_policy, consumer, status, input_tokens, output_tokens FROM events ORDER BY rowid DESC LIMIT 10;'
```

### 1、核对网关记录

在测试终端运行以下命令，按提示输入具备 `metrics:read` 的[管理访问密钥](./02-access-keys.md)。示例使用默认回环管理地址，读取进程统计和插件状态，只打印启动时间、快照信息与测试插件的记录。旧版管理端可能不提供此接口。401 时检查凭据，403 时核对权限，404 时核对路径和网关版本。

```bash
python3 - <<'PY'
from getpass import getpass
from http.client import HTTPConnection
from json import load

conn = HTTPConnection("127.0.0.1", 9080, timeout=5)

def metrics(path, token):
    conn.request("GET", "/admin/v1/metrics" + path, headers={"Authorization": "Bearer " + token})
    response = conn.getresponse()
    if response.status != 200:
        raise SystemExit(f"HTTP {response.status}")
    if response.headers.get_content_type() != "application/json":
        raise SystemExit("请核对管理接口路径和版本")
    return load(response)

try:
    token = getpass("请输入管理访问密钥 ")
    process = metrics("", token)
    data = metrics("/plugins", token)
    if not process["ready"] or process["revision"] != data["revision"]:
        raise SystemExit("网关未就绪或版本发生变化，请核对发布结果再查询")
    print("startedAt", process["startedAt"])
    print({k: data[k] for k in ("enabled", "revision", "capacity", "evictions")})
    rows = {row["id"]: row for row in data["rows"]}
    for name in ("auth-v1", "meter-v1", "meter-v2"):
        print(name, rows.get(name, "本次查询无此行"))
finally:
    conn.close()
PY
```

在无其他测试流量的实例上，每次发出一个业务请求，再查询一次。查询本身不会发起授权、生成报告或创建插件样本。

| 操作 | 预期变化 |
|---|---|
| 首次发布策略，尚未发出业务请求 | 对应 ID 的 `configured=true`。无历史样本时 `sampled=false`，最近结果和时间均为 `null` |
| 依次省略 Bearer、传入格式合法但值错误的令牌、传入正确令牌 | `auth-v1` 的 `lastAuthorization` 依次为 `rejected`、`denied`、`allowed`。前两次都收到 401，只有后两次调用插件 |
| 通过 `meter-v1` 发起长流 | 放行后 `inFlight` 回落，`reportPending` 仍占一个名额。流结束后，等待 `reportAcknowledged` 增加并核对上面的数据库记录 |
| 可选换版演练。保持旧流，另起计量示例，使用 `meter-v2.sock` 和独立的测试数据库，切换策略并发布 | 若已移除所有旧引用，`meter-v1` 显示 `configured=false`。旧流结束时查看旧行的完成报告。新请求按新 ID 记录 |

### 2、撤下示例进程

先切换到已经启动的替代插件或停用相关入口。停用认证插件前确认替代认证生效。按[换版排空步骤](../04-modules/04-extensions.md)核对旧请求与未确认的报告。删除旧 ID 的最后一条策略引用并发布后，尚未登记授权的旧请求返回 503。回滚恢复同名 ID 也不会放行这些请求。已登记的授权、长流报告和重试仍使用原套接字，插件须按原请求 ID 幂等处理。

确认示例进程不再被使用后，才执行下列命令。回退时先恢复原插件进程和持久状态，再恢复策略版本。

```bash
kill -TERM "$auth_pid" "$meter_pid"
wait "$auth_pid"
wait "$meter_pid"
```

上面的命令只停止初始两个进程。若另起了 `meter-v2`，结束演练时对它单独解除引用、核对排空并停止。正常退出会清理自己绑定的套接字。若异常退出留下同名文件，进程会拒绝覆盖。确认旧进程已终止、路径确为本插件的失效套接字后，才可由运维人员移除该文件。

## 三、实现自己的扩展

要接入已有身份或结算服务，可先[创建独立 Rust 插件](./10-plugin-starter.md)。起步工程只依赖本地 `plugins/sdk` 和 Tokio，在新目录就能独立运行测试。业务方法默认拒绝放行和确认。

手动建工程时，用 Cargo 的 `path` 依赖引用本仓库的 `plugins/sdk`，并在工程中启用 Tokio 的 `rt`、`macros`、`time` 和 `signal`。实现 `Plugin` 接口，将业务状态保存在实现类型中，交给 `serve`。

| 入口 | 输入和输出 | 开发要求 |
|---|---|---|
| `authorize` | 借用 `Authorize`，返回 `io::Result<Decision>` | 放行、未认证、禁止或超额由枚举表示。依赖不可用返回错误，不能用放行兜底 |
| `finish` | 拥有 `Finish`，返回 `io::Result<()>` | 完成持久操作后才能返回成功。失败会关闭连接，网关可能重试。默认实现拒绝报告 |
| `serve` | 绝对套接字路径、插件、退出信号 Future | 父目录限当前用户访问。最多 64 个活动连接，每个连接的读、处理、写总时限 5 秒 |

按网关配置给外部身份源单独设置更短的时限，覆盖连接、请求和响应。业务侧错误不得包含凭据。SDK 在 Tokio 任务上执行回调，超时取消依赖异步让出执行权。阻塞工作放入有并发上限的阻塞线程，已经启动的阻塞操作可能在连接关闭后继续执行。计量示例在进入阻塞线程前先取得单个 SQLite 连接的所有权，避免无界排队。

## 四、协议与计量边界

协议 v1 每次使用一个 Unix 流套接字连接。请求与响应各一帧，4 字节大端无符号长度后跟 UTF-8 JSON，长度只计算 JSON 字节，最大 16384 字节。字段采用 camelCase。请求共有 `version`、`requestId`、`revision`、`policy`、`route` 和可选的一对字段 `consumerPolicy`、`consumer`。前者记录认证策略，可能与绑定插件的 `policy` 不同。使用这对字段区分不同策略下的同名调用方。响应必须带原版本、原请求 ID 和适用于当前阶段的 `action`。

| `kind` | 额外请求字段 | 允许的 `action` |
|---|---|---|
| `authorize` | `method`、`report` 和可选的 `bearer`。令牌不含方案前缀 | `allow`、`unauthorized`、`forbidden`、`limited` |
| `finish` | `status`、`bytesIn`、`bytesOut` 和可选的 `usage`。已知用量包含 `inputTokens` 和 `outputTokens` | `ack` |

计量示例以 `requestId` 为唯一键，重复且内容相同的报告返回确认。同 ID 内容不一致、写入失败或缺少可信调用方时不确认。字节和 Token 用十进制文本保存以容纳整个无符号 64 位范围，缺失用量为 SQL NULL，实际零值为文本 `0`。示例对主数据库文件设 32 MiB 页数预算，日志等临时文件另计。到达容量后写入可能失败，请监测剩余空间并安排归档和对账，不要在重试窗口内删除去重记录。

网关的报告队列只驻留内存。进程崩溃、报告重试耗尽或插件长期离线都可能缺少记录。需要收费时，另外设计授权阶段的持久预留、按请求 ID 幂等结算、未完成预留的释放、价格版本、授权成功但响应丢失的补偿和供应商账单核对。取消或未报告的用量应进入待核对状态。仅靠这一张事件表无法保证金额准确。

## 五、维护和验证

```bash
cargo fmt --manifest-path plugins/Cargo.toml --all -- --check
cargo test --locked --manifest-path plugins/Cargo.toml --workspace
cargo clippy --locked --manifest-path plugins/Cargo.toml --workspace --all-targets -- -D warnings
```

从仓库根目录构建控制台和网关后，使用 Python 3.9 或更新版本运行隔离联调。若使用发行构建，将两处 `debug` 替换为对应的 `release` 目录。脚本只访问回环地址，在临时目录创建账号、测试凭据、套接字和数据库。

```bash
cargo build --locked --bin gatepine
cargo build --locked --manifest-path plugins/Cargo.toml -p gatepine-plugin-examples
python3 -B scripts/plugin-smoke.py --binary target/debug/gatepine --plugin-dir plugins/target/debug
```

脚本实际启动两个示例进程。认证插件退出后，受保护路由应返回 503。计量进程写入数据库后，测试中继会丢弃第一次确认，重试须沿用请求 ID，数据库行数不增加。脚本还核对普通空响应、真实零用量、AI 流正常结束和换版时取消的归属。改动协议时同时验证网关与插件两个 Cargo 锁文件。主网关的测试不会自动代替独立工作区验证。
