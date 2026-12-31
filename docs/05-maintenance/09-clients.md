# 隔离验证数据库与 SSH 客户端

> **对应代码**
> - `scripts/clients/run.py` — 临时 Docker 网络、网关发布、连接计数与清理
> - `scripts/clients/protocols.py` — 数据库事务、SSH 终端和文件传输
> - `scripts/clients/Dockerfile.ssh` — 临时 OpenSSH 测试镜像
> - `scripts/clients/test_clients.py` — 参数、隔离与判定单测
> - `src/stream/tcp.rs` — 双向转发与会话空闲释放
> - `src/pool.rs` — 节点维护与跨配置版本的在途计数
>
> **维护提示** — 调整 TCP 选点、维护语义、指标、管理接口、镜像或客户端选项时复核
> **最后验证** — 2027-01-01，10 项单测通过。Linux x86_64 容器运行 PostgreSQL 16，Linux ARM64 容器运行 MySQL 8.4、Redis 7 和 OpenSSH。均使用独立内部网络，各经过 5 次配置发布，取消后活动会话归零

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

正常时限为 `--hold-seconds` 加 120 秒。每次采样同时检查 [管理 API](../10-developer-api/01-management-api.md) 的 `revision`、`ready`、`active`、`connections.active` 和 `health[]` 的 `drain`、`inFlight`。维护中的旧会话保持原目标，跨节点切换只作用于新连接。参见[维护与排空](../04-modules/05-maintenance.md)。

| 客户端与服务端 | 实际核对内容 |
|---|---|
| [PostgreSQL 16/17 镜像](https://hub.docker.com/_/postgres) 与 [psql](https://www.postgresql.org/docs/16/app-psql.html) | 更新一行，用 [pg_stat_activity](https://www.postgresql.org/docs/17/monitoring-stats.html) 确认事务尚未关闭。恢复后提交，再执行一次更新并回滚，计数应为 1 |
| [MySQL 8.4 镜像](https://hub.docker.com/_/mysql) 与 [mysql](https://dev.mysql.com/doc/refman/8.4/en/mysql-command-options.html) | 禁用自动重连，更新后持有[会话锁](https://dev.mysql.com/doc/refman/8.4/en/locking-functions.html)，同样验证提交与回滚 |
| [Redis 7 镜像](https://hub.docker.com/_/redis) 与 [redis-cli](https://redis.io/docs/latest/develop/tools/cli/) | 以 [CLIENT LIST](https://redis.io/docs/latest/commands/client-list/) 确认命名连接在 MULTI 中排队一条 INCR，核对 EXEC 及再次读取的计数。CLI 断线时可能返回零，额外检查中断的事务没有返回第二次提交值 |
| [Alpine 3.23 OpenSSH](https://pkgs.alpinelinux.org/package/v3.23/main/x86_64/openssh) | 在客户端容器生成临时密钥，从两台测试容器读取各自主机公钥，严格校验主机。用 [ssh](https://man.openbsd.org/ssh.1) 分配伪终端，换版前后读回节点标记。并行保持两个终端时用 [scp](https://man.openbsd.org/scp.1) 经 SFTP 上传和取回 64 KiB 随机文件，逐字节比较 |

## 四、结果与恢复

每组清理完成后在标准输出写一行 JSON，包含协议、二进制摘要、镜像 ID、时限、发布次数、传文件大小和取消后连接数。仅当命令返回零且所选协议各有一条成功记录时通过。保留这些字段及测试机架构用于复测，原始测试结果不提交。该检查没有测量吞吐或长期内存趋势。

失败时标准错误给出协议和阶段，脚本尝试逆序删除本轮容器、匿名卷和网络。启动失败先核对架构、glibc、资源上限、镜像和 `curl` 是否可用。遇到事务等待超时先复核相应客户端版本与上表观察条件。脚本关闭原始容器日志，不输出请求正文或管理令牌。

若宿主中断或 Docker 停止导致清理失败，可按标准错误中本轮的完整标签列出遗留资源。以下标签仅为示例，替换为实际输出。逐个核对名称、标签和 ID 后，使用 `docker rm -fv` 删除本轮容器，再用 `docker network rm` 删除本轮网络。避免对整台机器做批量清理。

```bash
label=org.gatepine.gp12=gp12-0123456789abcdef
docker ps -a --no-trunc --filter "label=$label"
docker network ls --no-trunc --filter "label=$label"
```
