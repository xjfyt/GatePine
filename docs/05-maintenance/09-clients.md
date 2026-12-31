# 隔离验证数据库与 SSH 客户端

> **对应代码**
> - `scripts/clients/run.py` — 临时 Docker 网络、网关发布、连接计数与清理
> - `scripts/clients/protocols.py` — 数据库事务、SSH 终端和文件传输
> - `scripts/clients/postgres_drain.py`、`scripts/clients/test_postgres_drain.py` — PostgreSQL 事务与网关停机排空
> - `scripts/clients/Dockerfile.ssh` — 临时 OpenSSH 测试镜像
> - `scripts/clients/test_clients.py` — 参数、隔离与判定单测
> - `src/stream/tcp.rs` — 双向转发与会话空闲释放
> - `src/stream/tcp.rs`、`tests/test_tcp_drain.py`、`tests/test_tls_cutover.py` — 信号、半关闭与多域名透传
> - `src/pool.rs` — 节点维护与跨配置版本的在途计数
>
> **维护提示** — 调整 TCP 选点、维护语义、指标、管理接口、镜像或客户端选项时复核
> **最后验证** — 2027-01-01，本机 21 项模拟单测通过。原流程的 Linux x86_64 容器运行 PostgreSQL 16，Linux ARM64 容器运行 MySQL 8.4、Redis 7 和 OpenSSH。均使用独立内部网络，各经过 5 次配置发布，取消后活动会话归零。Linux x86_64 另以 7 次发布验证 PostgreSQL 换版后的 10 秒和 600 秒静默事务

## 一、适用范围

[GP-12](../09-archive/plans/2026-12-31-next-stage.md) 通过真实客户端检查 TCP 透传。每组新建一个 GatePine、一个客户端、两个相互独立的上游 A 和 B。两个节点有不同的标记，无数据复制。网关只转发字节，认证、数据库事务、SSH 主机密钥和文件协议由两端处理。换版指同一进程内发布新配置。此检查不覆盖进程热升级、真实数据库故障转移、TLS SNI 或 UDP。

每组使用独立的 [Docker 内部网络](https://docs.docker.com/reference/cli/docker/network/create/)，不发布宿主端口，不挂载宿主目录或 Docker 套接字。网关管理端只监听容器内的 `127.0.0.1:9080`，客户端只连接测试网络的 `gateway:12000`。上游初始化和状态核对使用上游容器自身的回环地址或临时文件。脚本没有外部地址、口令、宿主 SSH 或已有容器参数。

使用受信任的本机 Linux 容器环境。脚本限定本地 Docker Unix 套接字，确认端点后用空的临时 Docker 配置目录运行。网关数据、测试私钥和数据库文件使用 [tmpfs](https://docs.docker.com/engine/storage/tmpfs/)，内存页可能进入宿主交换空间。运行期间，Docker 管理者仍可查看测试环境变量或进入测试网络。管理员密码、数据库口令和 SSH 密钥均按测试生成，禁止换成真实凭据。

## 二、准备镜像与二进制

需要 Python 3.9 及以上、Docker CLI 和与容器架构相同的 Linux GatePine 可执行文件。每组顺序运行四个容器，每个最多一个 CPU 和 256 个进程。MySQL 上游每个内存上限 1 GiB，其他容器各 448 MiB。建议先为 Docker 留出至少 4 GiB 可用内存。镜像准备可访问上游，测试命令只用本地已解析的镜像 ID，缺少任一所选镜像时在建网前退出。

```bash
docker pull rust:1.97-bookworm
docker pull postgres:17-alpine
docker pull mysql:8.4
docker pull redis:7-alpine
docker build -t gatepine-client-openssh:alpine3.23 -f scripts/clients/Dockerfile.ssh scripts/clients
python3 -B -m unittest discover -s scripts/clients -p 'test_clients.py'
```

运行镜像需要 `curl` 和兼容的 glibc。可选 `--runtime-image rust:trixie` 或 `--postgres-image postgres:16-alpine`，需事先准备相应标签。单测只使用模拟调用。若已有 Linux 二进制，直接把下节的 `--binary` 指向它。若本机已有按仓库 `Dockerfile` 构建的 `gatepine:local`，可在仓库根目录从未启动的容器提取一次。

```bash
mkdir -p work
(
  set -eu
  source_id=$(docker create --pull=never --network none gatepine:local)
  trap 'docker rm -v "$source_id" >/dev/null' EXIT
  docker cp "$source_id:/usr/local/bin/gatepine" work/gp12-linux
)
```

## 三、执行与判定

先运行一次短检查，再增加第一条连接的空闲时长。`--hold-seconds` 默认 2，范围 1 至 600。若只验证一类客户端，`--protocol` 可选 `postgres`、`mysql`、`redis` 或 `ssh`，默认 `all`。

```bash
python3 -B scripts/clients/run.py --binary work/gp12-linux --protocol all
python3 -B scripts/clients/run.py --binary work/gp12-linux --protocol postgres --hold-seconds 300
```

| 配置版本 | 操作 | 通过条件 |
|---|---|---|
| 1 | 仅 A 接收新连接，握手后保持一条应用会话 | 客户端读到 A，事务或终端已进入等待，节点在途为 A=1、B=0 |
| 2 | 将 A 置为维护，允许 B，建立并保留 B 会话 | 新会话读到 B，两节点各有一条在途。先完成 B，再恢复旧 A，分别核对节点及结果 |
| 2 | 在 B 上重新开始事务或终端，停止该临时上游容器 | 原会话无法正常完成，客户端结束后连接计数归零 |
| 3 | 恢复 A，维护 B，使用全新连接 | 读到 A，数据库仍只有第一次提交的结果 |
| 4 | 将路由空闲时限缩短为 4 秒，保持静默 | 连接自行释放，指标中出现本路由用时至少 4 秒的 408，原会话无法正常完成 |
| 5 | 恢复正常时限，核对 A，重新建立会话后终止客户端容器 | 全局和节点在途归零，数据库上不再保留测试事务或会话锁 |

原有 5 次发布流程的正常时限为 `--hold-seconds` 加 120 秒。每次采样同时检查 [管理 API](../10-developer-api/01-management-api.md) 的 `revision`、`ready`、`active`、`connections.active` 和 `health[]` 的 `drain`、`inFlight`。超时记录须符合本次连接的版本、路由、服务、节点、协议和时长。维护中的旧会话保持原目标，跨节点切换只作用于新连接。参见[维护与排空](../04-modules/05-maintenance.md)。

| 客户端与服务端 | 实际核对内容 |
|---|---|
| [PostgreSQL 16/17 镜像](https://hub.docker.com/_/postgres) 与 [psql](https://www.postgresql.org/docs/16/app-psql.html) | 更新一行，用 [pg_stat_activity](https://www.postgresql.org/docs/17/monitoring-stats.html) 确认事务尚未关闭。恢复后提交，再执行一次更新并回滚，计数应为 1 |
| [MySQL 8.4 镜像](https://hub.docker.com/_/mysql) 与 [mysql](https://dev.mysql.com/doc/refman/8.4/en/mysql-command-options.html) | 禁用自动重连，更新后持有[会话锁](https://dev.mysql.com/doc/refman/8.4/en/locking-functions.html)，同样验证提交与回滚 |
| [Redis 7 镜像](https://hub.docker.com/_/redis) 与 [redis-cli](https://redis.io/docs/latest/develop/tools/cli/) | 以 [CLIENT LIST](https://redis.io/docs/latest/commands/client-list/) 确认命名连接在 MULTI 中排队一条 INCR，核对 EXEC 及再次读取的计数。CLI 断线时可能返回零，额外检查中断的事务没有返回第二次提交值 |
| [Alpine 3.23 OpenSSH](https://pkgs.alpinelinux.org/package/v3.23/main/x86_64/openssh) | 在客户端容器生成临时密钥，从两台测试容器读取各自主机公钥，严格校验主机。用 [ssh](https://man.openbsd.org/ssh.1) 分配伪终端，换版前后读回节点标记。并行保持两个终端时用 [scp](https://man.openbsd.org/scp.1) 经 SFTP 上传和取回 64 KiB 随机文件，逐字节比较 |

### 1、PostgreSQL 事务遇到网关停机

另用下列命令检查进程退出时的 TCP 排空。要求网关支持 `--tcp-drain-seconds`，运行镜像具备 Python 3、curl 和 awk。沿用上一节的本地镜像、临时内部网络和按标签清理方式。可单独选择 `--postgres-image postgres:16-alpine` 和 `--runtime-image rust:trixie`。

```bash
python3 -B -m unittest discover -s scripts/clients -p 'test_postgres_drain.py'
python3 -B scripts/clients/postgres_drain.py --binary work/gp12-linux
```

三个独立网关进程依次使用同一个容器地址和 TCP 端口 12000，数据目录各自独立。SIGTERM 后先确认管理和业务监听释放，再向新进程发布配置。接管间隔可能无法新建连接。原有会话继续由旧进程服务，客户端重连才会进入下一进程。该命令只验证普通 TCP 代理。

| 进程 | 操作与通过条件 |
|---|---|
| 第一进程，10 秒 | psql 将计数从 0 改为 1，保持未提交状态。发送 SIGTERM，第二进程上的新连接仍能读到 0。原会话提交，旧进程提前正常退出，重连读到 1 |
| 第二进程，3 秒 | 再次递增，持有未提交事务直至停机窗口结束。旧连接中断，数据库释放事务。进程必须正常退出，不能提前跳过窗口 |
| 第三进程，沿用默认设置 | 重连核对计数仍为 1，在途数归零，正常关闭 |

成功摘要的 `commitExitSeconds`、`timeoutExitSeconds` 从发送信号计至各进程退出，包含收尾时间。网关路由空闲时限为 120 秒。标准输出没有 SQL 正文或口令。若第一轮接管超过 10 秒、计数错误、事务滞留或清理失败，均判失败。回环验收无法推出真实数据库的故障恢复时长。

### 2、同端口的排空结果

Linux x86_64 发布构建的二进制 SHA-256 前缀为 `207462771abb`，使用 `rust:trixie` 和 `postgres:16-alpine`，Docker 内部网络不映射外部端口。第一次停机到旧进程退出为 1.069 秒，事务只提交一次。第二次为 3.023 秒，已断开的未提交更新没有生效。前后通过独立会话核对的值依次为 0、1、1，第三进程完成重连验证后活动会话为零。未将这一结果外推到 MySQL、SSH 或使用共享状态盘的进程。

同一二进制运行下列两组测试，覆盖普通 TCP、两个域名共用一个 TLS 透传入口、换版、回滚、半关闭、两工作线程与进程退出。共 8 项，连续三轮通过。首轮开发时，测试连接正好遇到监听队列关闭，Linux 返回连接重置。调整回环探针后，遇到重置会在原期限内继续探测，仍要求真正的连接拒绝。

```bash
export GATEPINE_TEST_BINARY="$PWD/target/release/gatepine"
python3 -B -m unittest discover -s tests -p 'test_tcp_drain.py'
python3 -B -m unittest discover -s tests -p 'test_tls_cutover.py'
```

### 3、PostgreSQL 换版后的长空闲

要检查已建立的事务能否跨过新配置的空闲时限，在单独选择 `--protocol postgres` 时增加 `--cutover-idle-seconds`。范围为 10 至 1,800 秒，省略时仍只执行原有 5 次发布。使用已准备好的本机镜像和 Linux 二进制，可以先用 10 秒核对流程，再用下列命令观察 10 分钟。

```bash
python3 -B scripts/clients/run.py --binary work/gp12-linux \
  --protocol postgres --hold-seconds 2 --cutover-idle-seconds 600
```

本组有 7 次配置发布。A 的初始时限为两个等待参数之和再加 120 秒。发布第二版切至 B，保留原 A 事务。第三版将新连接时限降到 4 秒，B 的第二笔更新必须超时并回滚，重连读到 1。随后才开始计算追加的静默时间。

脚本从管理端核对版本、维护状态、在途数和双向字节，从 A 容器本地确认同一后端仍持有同一未提交事务。静默期间不向业务连接发送查询。到期后原 A 事务应正常提交，结束记录仍归第一版。第四版恢复 B 的常规时限。后续继续原有断开、恢复、超时和取消检查，最后重启本轮客户端，重新连接 A 读回 1。

成功记录的 `cutoverIdle` 包含计划秒数、实测静默秒数、观察次数、旧 A 会话与超时 B 会话的版本和总耗时。看到超时记录归属不符、静默期业务字节变化、事务提前释放或取消后计数不符时，保留失败阶段并检查隔离环境。详细条件见[验收设计](../09-archive/specs/2027-01-01-postgres-idle.md)。

Linux x86_64 上的 PostgreSQL 16 与网关发布构建（SHA-256 前缀 `01c5b434f341`）完成两次独立演练。发布前各保持 2 秒，发布后分别静默 10 秒与 600 秒。第二次共观察 21 次，旧事务仍用第一版连接，约 608.4 秒后提交。B 的新连接在第三版约 4.015 秒时超时，更新回滚。两次演练均验证取消后活动会话归零及重连读回已提交的数据。覆盖的是隔离网络里的空闲事务，生产 NAT、防火墙与数据库自身的空闲时限仍需独立确认。

## 四、结果与恢复

每组清理完成后在标准输出写一行 JSON，包含协议、二进制摘要、镜像 ID、时限、发布次数、传文件大小和取消后连接数。仅当命令返回零且所选协议各有一条成功记录时通过。保留这些字段及测试机架构用于复测，原始测试结果不提交。该检查没有测量吞吐或长期内存趋势。

失败时标准错误给出协议和阶段，脚本尝试逆序删除本轮容器、匿名卷和网络。启动失败先核对架构、glibc、资源上限、镜像和 `curl` 是否可用。遇到事务等待超时先复核相应客户端版本与上表观察条件。脚本关闭原始容器日志，不输出请求正文或管理令牌。

若宿主中断或 Docker 停止导致清理失败，可按标准错误中本轮的完整标签列出遗留资源。以下标签仅为示例，替换为实际输出。逐个核对名称、标签和 ID 后，使用 `docker rm -fv` 删除本轮容器，再用 `docker network rm` 删除本轮网络。避免对整台机器做批量清理。

```bash
label=org.gatepine.gp12=gp12-0123456789abcdef
docker ps -a --no-trunc --filter "label=$label"
docker network ls --no-trunc --filter "label=$label"
```
