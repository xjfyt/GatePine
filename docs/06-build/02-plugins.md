# 用 Docker 运行和替换 Rust 插件

> **对应代码**
> - `deploy/plugins/Dockerfile`、`deploy/plugins/Dockerfile.dockerignore` — 插件镜像与构建输入
> - `deploy/plugins/compose.yaml` — 独立演练栈和第二个计量实例
> - `deploy/plugins/verify.py`、`deploy/plugins/check.py` — 临时项目管理及隔离回环检查
> - `deploy/plugins/test_verify.py` — 本地引擎、挂载边界、凭据和清理范围回归
> - `tests/test_plugin_drain.py` — 本机授权、跨版本报告、占用回收和样本容量回归
> - `plugins/sdk/src/lib.rs`、`src/plugins.rs` — 目录权限、对端 UID 和通信约束
>
> **维护提示** — 改动容器用户、套接字路径、插件进程参数、上报语义或 SDK 时同步验证
> **最后验证** — 2027-01-01，macOS ARM64 上 Python 3.9、3.12 各通过 5 项编排单测，6 项按 ID 回归各连续通过 3 轮。独立 Rust 示例插件通过 3 轮双账本切换、回退和停用检查。Linux ARM64 在同一网关镜像下分别用旧版文件检查和新版能力检查演练切换、离线与清理。macOS ARM64 与 Linux x86_64 回环通过 8 项插件换版检查，覆盖撤下、重新添加同名插件、迟到授权、原绑定报告重试与 SSE 取消。未对接业务账号

## 一、选用独立部署

[默认镜像与 Compose](./01-docker.md)不安装示例插件。使用外部身份系统或独立计量时，可以单独构建插件镜像，让网关通过 Unix 域套接字访问可信插件。此处用两个[参考实现](../10-developer-api/04-plugins.md)演练，不连接真实身份源和模型，不进行资金扣款。

独立栈所有服务均无外部网络、无宿主端口映射，使用容器内 UID、GID `10001:10001`，关闭额外权限并使用只读根文件系统。网关只监听自己的回环地址。验证进程临时加入该网关的网络命名空间，访问管理 API 和测试站点。只有宿主验证脚本使用 Docker CLI。任何容器都不需要挂载容器引擎套接字。

| 服务 | 可写数据 | 访问范围 |
|---|---|---|
| `gateway` | 独立网关数据卷 | 只读挂载插件套接字卷，不挂载计量库。测试调用方密钥只传给网关 |
| `auth` | 套接字卷 | 认证 ID 为 `auth-v1`，独立接收临时的业务 Bearer |
| `meter-v1` | 套接字卷和第一版计量库 | 计量 ID 为 `meter-v1`，仅接收网关确认的调用方身份和终态 |
| `meter-v2` | 套接字卷和第二版计量库 | 仅启用 `upgrade` 配置档后启动，默认用相同镜像模拟并行换版 |

同 UID 下的进程能共同写入套接字目录。只可放入经过审核、互相信任的插件。示例的环境变量用于注入临时凭据，管理 Docker 的人员可以查看容器环境。生产中先确定凭据分发与轮换方式。不要把真实值写进镜像、Compose 文件、命令参数或工单，不要公开完整的配置渲染与容器检查结果。

## 二、构建和自动演练

### 1、使用 Compose 和独立账本

从仓库根目录操作。需 Linux 容器环境、本机 Unix 套接字上的 Docker Engine、支持 Dockerfile 专用忽略文件的 BuildKit、支持 `up --wait` 的 Docker Compose v2，以及 Python 3.9 或更新版本。仅构建阶段和首次获取基础镜像需要外部依赖。已有当前源码的网关镜像时可以跳过第一条构建命令。

```bash
python3 -B -m unittest discover -s deploy/plugins
docker build -t gatepine:local .
docker build -f deploy/plugins/Dockerfile -t gatepine-plugins:local .
docker image inspect rust:1.97-bookworm --format '{{.Id}}'
python3 -B deploy/plugins/verify.py --gateway-image gatepine:local --plugin-image gatepine-plugins:local
```

[Dockerfile 专用忽略文件](https://docs.docker.com/build/concepts/context/#dockerignore-files)只放行插件清单、协议、SDK、两个示例及许可证。构建不传入业务凭据。检查器默认使用本地 `rust:1.97-bookworm` 里的 Python 3 和 SQLite，若尚未缓存可先拉取该基础镜像。检查器也支持 `--runtime-image rust:trixie`。脚本只用本地已有镜像，不自动拉取或构建，不要求宿主安装 SQLite。

单测不调用容器引擎。联测脚本创建随机命名的独立 Compose 项目和一次性测试凭据。运行前会输出项目名，正常完成返回零，依次显示 `PASS switch`、`PASS offline` 和 `PASS cleanup`。若任何断言失败，脚本返回非零并尝试回收本项目的检查进程、临时容器与数据卷，不删除镜像。强制终止后若有残留，按日志中的随机项目名和 `org.gatepine.plugin-check` 标签核对归属，只回收该次演练的资源。

1. 发布后先核对已引用但未采样的插件。缺少 Bearer 和认证插件拒绝均返回 401，分别检查本地拒绝与插件拒绝。有效 Bearer 能访问，后端收不到认证头。
2. `meter-v1` 接收一个流式请求，客户端收到首个事件后保持连接。切到 `meter-v2` 并发起新请求。此时旧 ID 已解除引用，仍占用一个报告名额。新 ID 应先归零，只有第二版账本写入新请求。
3. 让旧流正常结束。确认旧 ID 报告占用也归零，第一版保存原请求 ID、原配置版本及上报用量，第二版没有该记录。回滚配置后，新请求再由第一版记录。
4. 停止认证和第一版计量进程，受保护入口返回 503，两个 ID 分别记录离线且不遗留占用。移除受保护路由和插件引用后仍能访问独立入口，旧样本可继续查阅。

### 2、在本机复现取消和样本淘汰

在支持 Unix 域套接字的本机，也可单独运行下列回归。先构建当前网关，再用其绝对路径指定 `GATEPINE_TEST_BINARY`。未指定时测试会跳过。这里使用临时目录、协议替身和回环上游，容器演练另用真实 Rust 插件和两份独立的 SQLite 账本核对投递结果。

```bash
cargo build --locked
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" python3 -B tests/test_plugin_drain.py
```

除管理权限、同名合并、流取消和报告重试外，本机回归还检查三种边界。

- 保持一个已监听但无人接收的测试套接字，验证预览和读取监控都不会主动连接。
- 占满 64 个授权位后切换配置。绑定新 ID 的请求应由网关直接返回 503 并记录 `busy`，取消原请求后旧 ID 的授权和报告占用均归零。
- 保留旧流时另访问 512 个离线 ID，验证只淘汰空闲样本。排空后换成 4096 个全新策略引用，确认 4096 个未采样 ID 与 512 个历史样本能同时列出。

## 三、手工运行与换版

### 1、启动隔离实例

手工测试使用独立项目名。先用凭据管理工具向当前会话注入两个不同的临时环境变量。`GATEPINE_DEMO_BEARER` 为 16 至 2048 字节的可见 ASCII，不含空格。`GATEPINE_KEY_TEAM` 为测试调用方密钥，建议使用至少 32 字节随机值。下列命令保留手工数据卷。自动演练会另建项目，不会修改手工实例。

```bash
: "${GATEPINE_DEMO_BEARER:?需要临时业务 Bearer}"
: "${GATEPINE_KEY_TEAM:?需要测试调用方密钥}"
export GATEPINE_DEMO_BEARER GATEPINE_KEY_TEAM
docker compose -p gp-plugin-lab -f deploy/plugins/compose.yaml config --quiet
docker compose -p gp-plugin-lab -f deploy/plugins/compose.yaml up -d --wait
docker compose -p gp-plugin-lab -f deploy/plugins/compose.yaml --profile upgrade up -d --wait meter-v2
```

这些命令只启动空白实例和插件，没有附带管理员或路由。管理端位于网关网络命名空间内的 `127.0.0.1:9080`。接入自有部署时，沿用现有管理入口和受控业务网络，只移植插件服务、专用卷与网关的 `GATEPINE_PLUGIN_DIR=/run/gatepine/sockets` 等必要配置。不要直接叠加两个 Compose 文件，也不要用演练数据卷覆盖现有站点。

### 2、换版、排空和回退

1. 用[策略绑定示例](../04-modules/04-extensions.md)配置两个独立入口。认证采用 `credential: bearer`，计量同时绑定内置调用方凭据并启用 `report`。单条路由最多一个插件。
2. 替换时先启动新进程，保留新的 ID 和独立套接字。可给第二版指定另一个本地镜像标签 `GP_PLUGIN_NEXT_IMAGE`。使用临时请求确认新进程正常。预览检查参数但不探测插件在线状态，验收需要实际业务请求。
3. 切换目标策略的 `plugin.id` 并发布。用具备 `metrics:read` 的账号读取 [`GET /admin/v1/metrics/plugins`](../10-developer-api/01-management-api.md)，按下表复核后再停旧进程。回退前确认旧进程和账本可用，按原生配置历史恢复。

| 停旧进程前检查 | 如何判断 |
|---|---|
| 配置引用 | 核对 `revision` 和两个 ID 的 `configured`。旧 ID 仍为真时，排查其他策略，包括还没绑定路由的策略。同名 ID 的统计会合并 |
| 授权和报告 | 观察旧 ID 的 `inFlight` 与 `reportPending`，两项都要回到零。旧流结束前可能只有报告名额仍被占用。全局 `GET /admin/v1/metrics` 的 `plugins` 还包含新版流量 |
| 完成与失败 | 持续核对旧请求结束情况、`reportFailed` 的变化和插件侧账本。删除全部旧引用并发布后，尚未登记授权的旧请求返回 503。已登记的授权可继续，报告失败也会释放占用 |
| 缺少样本 | 重启会清空样本，超过 512 个 ID 后空闲样本可能被淘汰。旧 ID 消失或 `sampled=false` 时要靠旧请求和账本核对，不能据此确认全部投递成功 |

### 3、停用和清理

先恢复其他认证方式或移除受保护路由，再撤除插件引用并排空旧流。仅停止容器会让绑定中的受保护请求返回 503。结束整个手工演练可使用下列命令。

```bash
docker compose -p gp-plugin-lab -f deploy/plugins/compose.yaml --profile upgrade down
unset GATEPINE_DEMO_BEARER GATEPINE_KEY_TEAM
```

## 四、排查启动和计量问题

插件镜像预先创建 `0700` 的套接字目录和计量目录。新建的空卷依靠 [Docker 卷初始复制](https://docs.docker.com/engine/storage/volumes/#mounting-a-volume-over-existing-data)取得这些目录。已有非空卷不会自动修正权限。网关只读挂载且关闭初始复制。网关、插件必须看到相同的目录属主。换主机、指定不同用户或启用用户命名空间映射时先在新建的测试卷核验。

容器健康检查每两秒执行一次[只读能力检查](../10-developer-api/07-plugin-check.md)，确认当前套接字能在时限内返回受支持的声明。只有示例镜像使用这项定时检查。默认网关不运行探测，也不产生模拟授权和计量事件。

升级自旧镜像时，先确认新旧两代镜像都带有检查程序，插件已显式声明能力。旧插件仍能按 v1 协议接收业务调用。缺少声明时新版示例会显示不健康，先用原有编排启动旧版，或为旧服务单独提供与其兼容的检查，再安排换版。检查通过不能证明外部身份服务或账本可用。

异常断电可能留下失效的同名文件。先核对持有者、运行状态及数据卷归属，再按[插件开发指南](../10-developer-api/04-plugins.md)处理，禁止直接清空共享目录或计量库。数据库满、进程退出或报告重试耗尽都可能产生未确认记录，需要独立对账。示例只保证已持久化的同一请求 ID 不会重复写入该库。跨库合并和财务结算另行设计。
