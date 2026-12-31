# Docker 构建与单机部署

> **对应代码**
> - `Dockerfile` — 控制台、网关和运行镜像
> - `.dockerignore` — 构建上下文白名单
> - `compose.yaml` — 服务、端口、数据卷与运行权限
> - `src/auth/login.rs` — 首次管理员初始化条件
> - `.github/workflows/ci.yml` — 自动检查
>
> **维护提示** — 构建阶段、运行用户、数据路径、端口、登录条件或自动检查变化时同步更新
> **最后验证** — 2027-01-01，复核 Compose 对小时统计变量的解析，未用生产数据卷重建容器

## 一、首次启动

在仓库根目录使用 Docker Engine、BuildKit 和 Compose 插件。示例把宿主端口绑定到回环地址。建议使用 Docker Engine 28 或更高版本，旧版可能会允许同一二层网段的其他主机访问回环映射，详见 [Docker 端口发布说明](https://docs.docker.com/engine/network/port-publishing/)。

1. 在密码管理器中生成一个高强度临时令牌。用 Bash 执行以下命令，在提示处粘贴令牌，输入内容不回显。Compose 将令牌从当前环境传给容器，未写入镜像。
2. 访问 [本机管理台](http://127.0.0.1:9080/)，输入这枚令牌并创建首个管理员，密码长度为 12 到 256 个字符。容器内收到的连接可能来自网桥，首次非回环请求需要初始化令牌。已配置令牌时，直接回环请求同样需要校验。
3. 确认可以登录后移除令牌，重新创建服务。数据库和站点保存在数据卷里，重新创建容器会短暂中断连接。

```bash
docker compose config --quiet
read -rs -p '临时初始化令牌 ' GATEPINE_BOOTSTRAP_TOKEN
echo
export GATEPINE_BOOTSTRAP_TOKEN
docker compose up --build -d
docker compose ps
curl -fsS http://127.0.0.1:9080/admin/v1/status
```

确认状态中的 `initialized` 为 `true` 后执行以下两行。移除前，具有容器检查权限的人员能够读取该环境变量。不要共享环境清单和初始化凭据。

```bash
unset GATEPINE_BOOTSTRAP_TOKEN
docker compose up -d --force-recreate --no-build
```

## 二、业务端口

Compose 可以透传单点登录所需的 `GATEPINE_OIDC_*` 环境变量。初次部署可全部留空。企业登录入口与外部回调要求见[单点登录配置](../03-config/02-single-sign-on.md)。

初始化仅建立管理员。添加业务入口时，先确认 Compose 中有相应映射，再在控制台创建监听器、服务和路由并发布。容器中的业务监听地址可选 `0.0.0.0`。

| 宿主机回环端口 | 容器端口 | 用途 |
|---|---|---|
| 9080/TCP | 9080/TCP | 管理界面与管理 API |
| 8080/TCP | 8080/TCP | HTTP 示例 |
| 8443/TCP | 8443/TCP | HTTPS 示例，需配置证书 |
| 9000/TCP | 9000/TCP | TCP 转发示例 |
| 9000/UDP | 9000/UDP | UDP 转发示例 |

对外发布时仅调整需要的业务映射。例如将宿主机指定地址的 443 转给容器 8443。修改映射后执行 `docker compose up -d`。控制台中的监听器无法替 Docker 新增宿主映射。管理监听在容器内绑定 `0.0.0.0:9080`，同一 Docker 网络中的其他容器仍可能直连管理端口。保持该网络独立，远程管理建议通过可信隧道访问本机回环。

## 三、持久化与静态站点

Compose 透传可选的 `GATEPINE_POOL_KEYS` 与 `GATEPINE_POOL_IDLE`，分别控制回源池键总量与每池空闲连接数。默认留空时由程序使用内置值，具体选择见[容量对照](../05-maintenance/04-performance.md)。

若要跨重启保留[本机小时统计](../05-maintenance/12-hourly.md)，在部署环境设置 `GATEPINE_METRICS_HISTORY_HOURS` 为 1 至 744，再创建或计划内重建容器。不设置或设为 0 时关闭，旧文件仍保留在原卷中。环境变量改动需要重建容器，请先备份并安排连接排空。

镜像以 UID 和 GID 10001 运行，Compose 启用只读根文件系统，应用数据写入名为 `gatepine-data` 的项目数据卷。首次创建空卷时会继承镜像预置的目录，参见 [Docker 卷说明](https://docs.docker.com/engine/storage/volumes/)。改用已有宿主目录时，先为运行用户授予数据目录写权限，保护证书私钥并保持最小读取范围。

| 路径 | 用途 |
|---|---|
| `/data` | 账户与配置数据库，以及对应的 SQLite 事务文件 |
| `/data/metrics-hourly.db` | 可选小时合计。主库最多 4 MiB，事务和文件系统另留空间 |
| `/data/certs` | 证书链与私钥，限制其他用户读取 |
| `/data/sites` | 静态站点根目录，站点配置只填相对目录 |

若本机已有构建产物，可在 Compose 服务的 `volumes` 下保留原数据卷，增加只读绑定。下面的 `./portal-dist` 需已存在且容器用户可读。重新创建服务，然后在站点配置里填写 `portal`。

```yaml
services:
  gatepine:
    volumes:
      - gatepine-data:/data
      - ./portal-dist:/data/sites/portal:ro
```

更新前先停止写入，备份整个数据卷以及单独挂载的站点。备份含账户、令牌摘要与证书材料，应限制权限。保留项目名和卷名。停止服务可用 `docker compose stop`，正常更新使用 `docker compose up --build -d`。删除卷会同时清除账户和已发布配置。

## 四、镜像与自动检查

需要减少本地镜像占用时可按[精简容器镜像与同版本回切](./03-compact.md)选择 `--target compact`。默认镜像和 Compose 配置不变。若持续处理大模型长流，先按[内存对照与可选覆盖](../05-maintenance/16-stream-memory.md)检查空闲窗口。常规启动保持基础镜像的分配策略。

同一 Cargo 缓存可供不同工作目录顺序使用。构建脚本生成的资源表只记录控制台内的相对文件名，Rust 在编译当前包时从当前 `web/dist` 读取文件。替换不同版本的前端产物后仍需确保构建脚本重新扫描文件列表。Docker 构建会显式刷新 `build.rs` 的时间戳。并行构建不同源码时请分别设置 `CARGO_TARGET_DIR`。

镜像构建先用 Node.js 24 执行 `npm ci` 和 `npm run build`，再用 Rust 1.97 按 `Cargo.lock` 编译，嵌入 `web/dist`。运行阶段基于 Debian Bookworm Slim，仅复制网关二进制、许可证与 CA 证书包。开发工具链和仓库工作数据不进入运行镜像。可以独立在仓库根目录构建本地标签。

```bash
docker build -t gatepine:local .
```

GitHub Actions 在主分支推送、拉取请求或手动触发时运行。作业只需要仓库内容读取权限，检查文档、Compose 配置、前端资源校验与构建、Rust 格式与测试，并使用隔离实例执行带 TLS 的回环验证，另跑迁移和证书轮换测试。WebSocket 与双向 gRPC 在独立的 Python 3.12 环境中执行三次热更新验证。浏览器步骤使用 Chromium 操作嵌入式控制台并在临时身份平台验证单点登录。工作流不发布镜像。
