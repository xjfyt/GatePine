# 精简容器镜像与同版本回切

> **对应代码**
> - `Dockerfile`、`.dockerignore` — 共用构建输入、运行库清单和两个镜像目标
> - `scripts/verify_compact.py`、`tests/test_compact_image.py` — 离线回环、空卷预置、重建与回切验证
> - `scripts/smoke.py` — 管理客户端、临时证书和混合站点夹具
>
> **维护提示** — 更新 Debian 基础镜像、Rust 依赖、架构、卷权限或默认启动参数时，同步核对两个目标的构建与同卷回切
> **最后验证** — 2027-01-01，Linux ARM64 与 x86_64 均完成两种解析方式和同卷重建回切。Python 3.9.6、3.12.13 和 3.14.4 各通过 9 项离线回归

## 一、何时选用

[默认镜像](./01-docker.md)保留 Debian Bookworm Slim 和系统工具。部署带宽或本地镜像存储受限时，可选 `compact`。它继续使用同一份 Rust 二进制和嵌入式控制台，运行层只带必要文件。两个目标都默认使用 UID/GID `10001:10001`、数据目录 `/data` 和管理端口 `9080`。业务端口仍需按部署单独映射。

精简目标限定 Linux amd64 与 arm64。无 Shell、包管理器和容器内诊断命令，不适合依赖 `docker exec … sh`、自定义 NSS 模块或完整时区数据库的部署。排障可用主机日志、管理 API 和[独立插件工具](../10-developer-api/04-plugins.md)。精简的是镜像存储，进程内存、长流占用及吞吐仍需按[内存手册](../05-maintenance/16-stream-memory.md)和[性能手册](../05-maintenance/04-performance.md)分别验证。

## 二、构建和核对

从同一源码目录连续构建。使用 [Docker 多阶段构建](https://docs.docker.com/build/building/multi-stage/)和 BuildKit，指定 `--target compact` 才选择[空白运行层](https://docs.docker.com/build/building/base-images/#create-a-minimal-base-image-using-scratch)。不指定目标时仍生成默认镜像。构建上下文沿用项目白名单，勿把真实凭据放进源码目录。

```bash
docker build -t gatepine:local .
docker build --target compact -t gatepine:compact .
python3 -B scripts/verify_compact.py --standard gatepine:local --compact gatepine:compact
```

验证脚本需要 Python 3.9 及以上版本、本机 Docker Unix 套接字和已有的同架构镜像。辅助镜像默认为 `rust:1.97-bookworm`，可用 `--helper` 指定另一份本机受信任的 Linux 镜像，其中需要 `python3`、标准库和 `openssl`。运行时不会拉取镜像或公开端口。脚本只使用本次生成的空卷、临时身份与证书，结束时清理带有本次标识的容器和卷。主机异常中断后可按启动时打印的标识核对残留资源。

| 核验项 | 通过条件 |
|---|---|
| 两份镜像 | 同平台、同启动入口与默认目录，精简镜像的 Docker 本地 `Size` 小于默认镜像。输出按字节计，不代表仓库传输流量 |
| 文件 | 逐字节摘要核对可执行文件和 CA 证书包。动态库和包版本按本节下方清单追踪 |
| 首次启动 | 非特权进程在只读根文件系统下创建账号，`/data`、`/data/sites`、`/data/certs` 的权限均为 `0700`。访问嵌入式管理台、导入临时证书、发布并验证混合站点 |
| 重建与回切 | 同一个测试卷先重建精简容器，再启动默认容器。两次都重新登录，核对相同版本、HTTP 静态资源、域名回源与 HTTPS 证书 |

测试使用隔离回环网络。默认名称解析检查使用独立测试域名和容器内的主机映射。还可单独检验 glibc 的 DNS 查询。此时移除测试域名映射，在网关容器内指定回环解析器。辅助进程只回应 `origin.gatepine.test` 的测试查询，并确认每次启动都收到地址请求。

```bash
python3 -B scripts/verify_compact.py --standard gatepine:local --compact gatepine:compact --dns-probe
```

DNS 演练要求 Docker 的隔离网络允许非特权用户绑定回环 UDP 53。如果在 `dns-bind` 阶段失败，先核对运行环境，保留默认检查结果并将 DNS 一项标为未验。无需变更宿主机权限或接入外部网络。两组都未覆盖外部解析服务、企业 CA 或公有证书签发。[地址变化与失效演练](../04-modules/03-dns.md)独立进行。

验证失败时先看报错阶段。二进制或 CA 不同应重新核对源码、目标平台、基础镜像和构建缓存。权限或证书异常时保留原部署，先用临时卷排查。

### 1、同构建的尺寸与运行检查

2027-01-01 使用 `b7de0c4` 的应用与本次 Dockerfile 构建。每个测试容器限 1 个逻辑 CPU 和 512 MiB 内存。每行的两个镜像使用相同的二进制和 CA 包。按验证主机上的 `docker image inspect` 读取字节数，摘要列为 SHA-256 前 12 位。

| 验证平台与 Engine | 默认镜像 | 精简镜像 | 减少 | 二进制 | CA 包 |
|---|---:|---:|---:|---|---|
| ARM64 · 29.8.2 | 112,631,530 | 18,522,928 | 83.6% | `cc790ff5fcd9` | `a3413a37a8e0` |
| x86_64 · 29.1.3 | 94,835,328 | 20,537,922 | 78.3% | `ab5069e02e7d` | `a3413a37a8e0` |

AMD64 经异架构构建后导入原生 x86_64 服务器实测。镜像存储驱动、导入方式和基础镜像会影响本地 `Size`，只比较同一行内的差异。这里的样本无法预测进程空闲内存、CPU 或吞吐。构建阶段使用 [Docker 目标架构参数](https://docs.docker.com/build/building/variables/) `TARGETARCH` 隔离 Rust 的产物缓存，两种目标仍复用同一架构的构建。升级工具链或换构建平台后须重新验证。

首次检查因脚本未识别 Debian 包名中的 `:arm64` 后缀而中止。调整为只接受无后缀或与目标架构相同的包名后，主机映射与独立 DNS 两组均通过。每组依次测试首次建站、同卷重建和回切，网站访问覆盖静态页面、Range、HTTPS、路径重写、SSE 与上游 404。独立 DNS 组在三次启动后都观测到新的私有查询，测试容器和卷已清理。

## 三、维护运行依赖

动态加载器分别采用 Debian 12 的 [amd64](https://packages.debian.org/bookworm/amd64/libc6/filelist) 和 [arm64](https://packages.debian.org/bookworm/arm64/libc6/filelist) 路径。精简目标从同版 Debian 运行环境复制 glibc、数学库、[GCC 运行库](https://packages.debian.org/bookworm/libgcc-s1)、名称解析库和 UTC 时区文件。保留 `files dns` 解析顺序，由 [Docker 网络](https://docs.docker.com/engine/network/#dns-services)提供容器自己的主机映射和 DNS 设置。CA 文件与默认镜像均来自构建阶段，更新时必须重新构建。上游 TLS 的根证书和服务端名称配置另见[探活说明](../04-modules/03-dns.md)。

镜像内 `/usr/share/doc/gatepine/runtime-packages` 记录运行文件来源包和版本，`/usr/share/doc/` 与 `/usr/share/common-licenses/` 保留相关许可材料。GatePine 项目许可证位于 `/usr/share/doc/gatepine/LICENSE`。运行库独立遵循各自的许可。精简镜像无完整软件包数据库，维护时应同步核对基础镜像、运行包清单和对应源码版本。依赖或许可变更后，先更新文件清单，再对两个架构分别构建和验证。

## 四、启用与恢复

按[部署手册](./01-docker.md)初始化。首次运行使用新空卷，[Docker 的空卷复制机制](https://docs.docker.com/engine/storage/volumes/#mounting-a-volume-over-existing-data)会预置目录。已有卷及宿主目录不会被自动修复。变更前先排空长连接、停止写入并备份整个数据卷和额外挂载，保留原镜像、项目名、卷名、网络与所有业务覆盖文件。

若使用 Compose，在现有部署的独立覆盖文件中设置目标并使用专用镜像标签。

```yaml
services:
  gatepine:
    image: gatepine:compact
    build:
      target: compact
```

用 `docker compose -f compose.yaml -f compose.compact.yaml config --quiet` 检查合并结果。已有其他覆盖文件时保留原始顺序并把此文件放在最后。确认已验证的镜像在本机后，按相同文件顺序执行 `up -d --no-build --pull never --no-deps --force-recreate gatepine`，等待状态恢复，再核对管理端、版本、证书和业务请求。切回时去掉本次覆盖，恢复原有镜像标签并重建同一服务。重建会断开剩余连接。不得并行启动两个网关写同一目录，也不要删除卷。跨版本回退需要另行核对数据兼容性及[冷备恢复](../05-maintenance/01-operations.md)。
