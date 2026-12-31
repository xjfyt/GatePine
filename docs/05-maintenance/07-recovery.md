# 停机备份与恢复预检

> **对应代码**
> - `scripts/recovery.py` — 只读清单、空目录检查和显式冷复制
> - `src/main.rs`、`src/history.rs`、`src/auth.rs` — 数据目录锁、发布历史与身份库
> - `tests/test_recovery_preflight.py` — 临时目录内的预检与恢复用例
>
> **维护提示** — 修改目录结构、站点摘要格式、SQLite 表、保留版本数、插件路径或环境引用字段时同步核对
> **最后验证** — 2027-01-01，macOS ARM64 上 Python 3.9.6 与 SQLite 3.54.0、Python 3.12.13 与 SQLite 3.50.4 各通过 17 项恢复预检。Linux x86_64 同样通过 17 项。覆盖站点摘要、同长度替换和缺失文件、 WAL 有无辅助文件、可选小时库、孤立回滚日志、两次冷复制、HTTPS 及恢复后读取小时记录

## 一、先停机并确认备份范围

本工具供 Linux 和 macOS 上的单机运维使用。需要 Python 3.9 或更高版本，内置 SQLite 3.37 或更新版本，以支持配置库的 STRICT 表。脚本使用标准库，无需给网关镜像安装 Python。预检面向已初始化、已经迁移到当前表结构的实例。旧版缺少权限表或操作记录表时，先按旧版流程在隔离副本上验证升级。

1. 停止接收新流量，排空连接，停止 GatePine。暂停证书轮换、站点部署和其他目录写入。源目录、空目标和临时工作区只交给可信的本地运维用户，禁止并发修改。容器按[部署说明](../06-build/01-docker.md)核对真实卷和只读挂载。
2. 用与网关相同的系统用户访问数据。源需含原来的 `.gatepine.lock`、`auth.db`、`gateway.db`、`sites/` 和 `certs/`。脚本以共享锁排斥持有[独占锁](https://doc.rust-lang.org/std/fs/struct.File.html#method.try_lock)的运行实例。锁丢失或占用时停止，不要删除或补建锁绕过检查。
3. 为临时数据库副本和备份选择受限、加密且有足够容量的本地存储。以下示例中的目录由操作者指定，均须在源目录之外。不要把源数据、检查报告或副本提交到仓库。

```bash
umask 077
mkdir -m 700 ./gp-scratch ./gp-backup
python3 -B scripts/recovery.py --source ./stopped-data --scratch ./gp-scratch \
  --destination ./gp-backup
```

默认仅输出 JSON 清单。提供 `--destination` 会额外检查目标是否由当前用户独占、可写、已有且为空，剩余空间是否至少可容纳源文件的逻辑字节数。即使只有一个隐藏文件也会拒绝。省略 `--scratch` 时在系统 `/tmp` 下建立独占临时目录，正常退出时清理。预检不会在源和目标产生新的文件。不要把标准输出重定向到源或目标内。

## 二、解读预检清单

检查通过时进程返回 0，`ok` 为真。检查失败时返回 1，查阅 `errors` 和依赖的 `state`。命令行参数不正确时返回 2。报告包含相对资源路径和变量名，只交给获准的运维人员。脚本不会输出用户名、凭据、密钥值、配置正文、审计内容、证书内容或外部绝对路径。

| 字段 | 核对内容 |
|---|---|
| `accounts` | 账号总数、已启用且设置了本地密码的管理员数、管理访问密钥记录数、OIDC 绑定数。至少应有一名本地管理员，实际口令需另验 |
| `history` | 最早与最新版本、保留条数、审计条数、待处理操作数。版本从 1 连续递增，保留最近 100 条，未发布实例为版本 0 |
| `storage` | 可见普通文件数和逻辑字节数，不包含锁。磁盘配额、文件系统开销和稀疏文件仍需另留余量 |
| `siteDigest` | 显式启用站点核对时返回。含 `value`、`files`、`directories` 与 `bytes`，依次为完整摘要值、普通文件数、子目录数和文件总字节数 |
| `dependencies` | `kind` 区分站点、SPA 入口、证书对、变量和插件。`revision` 为最后引用的版本。`unchecked` 表示本次只列出运行环境依赖 |
| `external` | 声明的挂载和系统可识别的站点或证书挂载。列出源视图下的相对位置与可见状态 |
| `warnings` | 仅历史版本缺件、存在未终结操作等需要人工核对的事项 |
| `copied` | 仅在显式冷复制全部完成且逐文件读回比对后为真 |

每次都检查两库的一致性、外键、关键表和保留版本的配置 JSON。先将数据库与可见的辅助文件一起复制到独占临时目录，SQLite 只打开临时副本。部分环境读取 [WAL 格式](https://sqlite.org/wal.html#read_only_databases)时需要创建辅助文件。为兼容这类环境，临时副本以 [`mode=rw`](https://sqlite.org/uri.html#recognized_query_parameters) 打开，并设置 [`query_only=ON`](https://sqlite.org/pragma.html#pragma_query_only) 限制 SQL 修改。引擎可以在临时目录处理日志。完成后删除临时副本，源库及其辅助文件保持原样。显式冷复制也直接从停机源目录读取。`integrity_check` 未涵盖外键，故另执行 [foreign_key_check](https://sqlite.org/pragma.html#pragma_foreign_key_check)。

现行版本缺少站点目录、SPA 的 `index.html` 或证书对会阻止复制。用 [Python TLS 加载接口](https://docs.python.org/3/library/ssl.html#ssl.SSLContext.load_cert_chain)核对 PEM 和密钥配对，不会交互索要口令。证书有效期、域名覆盖、链信任和 Rust TLS 加载结果须在隔离环境复核。仅旧版引用的缺件默认警告，若要求所有保留版本均可回滚，追加 `--all-revisions`。

## 三、处理外部依赖

从数据库只能知道相对挂载位置。Docker 的同设备绑定可能无法自动识别，宿主单独读取卷时也可能只看到空占位目录。务必在与实例相同的挂载视图下检查，按实际情况重复声明 `--external sites/portal` 或 `--external certs`。声明的目录必须可访问且非空，也可声明证书目录里的单个文件。复制会读取当时可见的内容，恢复后如需继续绑定外部目录，应单独配置挂载并核对版本。首次记录站点摘要前，应按发布清单确认所有资源都在正确的挂载视图中。

默认不读取网关的环境值。恢复机可追加 `--check-runtime`，从已配置的运行环境检查以下依赖。不要把密钥写入参数或脚本。若省略该选项，即使指定 `--all-revisions`，依赖状态 `unchecked` 仍不阻止离线备份。

- 单密钥、调用方各密钥引用和模型供应商变量必须非空。若存在绑定的 OIDC 用户或已设置任一 OIDC 必填项，还会检查四项基本设置。
- 若设置了 `GATEPINE_UPSTREAM_CA`，检查附加 PEM 文件能否加载。单凭数据库无法发现过去存在、如今已移除的环境设置，仍需另存部署参数清单。
- 插件引用需有专用 `GATEPINE_PLUGIN_DIR`，检查绝对路径、真实目录、0700 权限和对应的 `.sock` 类型，不连接、不发授权请求。按[插件说明](../04-modules/04-extensions.md)独立安装插件程序并另行恢复它的配置和计量数据库。

环境检查不验证密钥正确性、OIDC 身份源或插件实际可用性。环境值、外部信任根、定时任务和插件自身的状态由运维人员另外保管。

### 1、核对站点发布物

若只检查入口文件，缺失一份脚本或挂回同名站点的另一版资源也可能通过。停机且确认当前发布物齐全后，使用 `--site-digest` 在清单中增加站点摘要。保存成功报告中的完整 `siteDigest.value`，与备份版本、挂载清单一起在受控位置另存。恢复时从该记录读取期望值，勿从待查副本现算一个值再用它核对自身。未选择此项时，默认预检不会为摘要读取站点文件正文。

```bash
python3 -B scripts/recovery.py --source ./stopped-data --scratch ./gp-scratch \
  --external sites/portal --site-digest

# 将独立留存的完整值放入 EXPECTED_SITES，先对备份预检
python3 -B scripts/recovery.py --source ./gp-backup --scratch ./gp-scratch \
  --external sites/portal --expect-site-digest "$EXPECTED_SITES"
```

`--expect-site-digest` 已包含计算摘要的步骤。使用单机目录时可省略示例中的外部挂载参数。实际恢复时请在同一条 `--copy` 命令中再次传入期望值。恢复机重新绑定外部目录后，在启动前按最终挂载视图再做一次核对。

- 范围含 `sites/` 下所有可见普通文件和子目录，含空目录、隐藏条目与当前配置未引用的文件。计数不含根目录本身。时间戳、权限、数据库、证书与部署参数均不参与。保持原有的符号链接和特殊文件禁令。相同逻辑名称若在目标文件系统上改变了编码、大小写或 Unicode 规范形式，摘要也可能发生变化。
- `value` 使用 `sites-v1-sha256:` 前缀和 64 位小写十六进制字符。计算 SHA-256 时先写入 ASCII 字符串 `gatepine:sites:v1` 和一个零字节。按相对 `sites/` 的完整路径原始字节升序处理，以 `/` 分隔路径。每项依次写入单字节 `D` 或 `F`、路径字节数、路径字节、正文长度和正文。目录的正文长度为零。两处长度均使用 8 字节无符号大端整数。
- 核对时按路径排序，内存随条目数和路径长度增长。文件按 256 KiB 分块读取。启用摘要的预检会额外读取一遍源站点，显式复制还会在逐文件读回校验后再读取一遍目标站点。报告仅增加合计与摘要，无法指出具体差异文件。摘要独立留存便于发现损坏或错版，无法证明备份来源。它不能替代停机、停写和对发布清单的核对。
- `invalid_site_digest` 表示期望值格式错误，`site_digest_mismatch` 表示源与期望值不符。二者均返回 1，复制尚未开始，空目标仍为空。读取时发现文件长度变化会报 `site_size_changed`。复制后目标摘要与预检值不同会报 `copied_site_mismatch`，保留 `.incomplete`，`copied` 仍为假。不要使用未完成的副本。

## 四、显式复制并验证恢复

仅当确认清单和目标后加 `--copy`。未指定空目标时不会复制。新目录和文件分别使用不宽于 0700 与 0600 的权限，归当前用户所有。源根目录仅允许上述受管项与 SQLite 辅助文件，拒绝符号链接、设备和套接字。复制不重建原来的 ACL、扩展属性、硬链接关系或挂载配置。

```bash
python3 -B scripts/recovery.py --source ./stopped-data --scratch ./gp-scratch \
  --destination ./gp-backup --copy
mkdir -m 700 ./gp-restore
python3 -B scripts/recovery.py --source ./gp-backup --scratch ./gp-scratch \
  --destination ./gp-restore --check-runtime --copy
python3 -B scripts/recovery.py --source ./gp-restore --scratch ./gp-scratch --check-runtime
```

复制不会替换已有条目。目标出现 `.incomplete` 或中途断电、空间不足时，勿启动该目录。保留原件，改用新的空目录重试。报告中出现 `source_busy` 先确认网关已停止，出现 `invalid_database` 时检查 SQLite 版本、两库及辅助文件是否来自同一次停机。不要手动删除 WAL 文件。

对照恢复前后的账号数、发布版本、站点与证书清单。先用原版本二进制在隔离网络启动副本，核实 `/healthz`、管理员登录、历史版本、站点资源、TLS 握手和真实业务回源，再做升级。更改管理端口不会改变已保存的业务端口。异常时停止副本，按[恢复手册](./01-operations.md)切回原程序与原目录。预检通过仅表示本次所列项目满足条件。

启用过[本机小时统计](./12-hourly.md)时，显式冷复制会带上可选的 `metrics-hourly.db`。正常关闭后可只有主库。若同目录仍有 `metrics-hourly.db-journal`，两者一起复制，不单独打开、重放或丢弃回滚日志。若只有日志没有主库，预检以 `orphan_hourly_journal` 停止。请人工核对停机状态、挂载路径和完整备份，勿凭空创建主库。其他同名前缀文件仍不在允许列表内。

预检只对 `auth.db` 和 `gateway.db` 执行数据库结构与业务检查。若要保留统计，请以原保留期在隔离副本启动后核对历史接口和已知小时的合计。恢复转发时可独立关闭小时统计。

## 五、隔离复测

下面的用例只操作临时目录。提供已构建的二进制并安装 OpenSSL 时，还会启动独立实例，生成一次性证书并演练两次复制、站点摘要核对、管理员登录、版本查询、小时合计读取和 HTTPS 页面及脚本访问。检查命令最后的跳过项。

```bash
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" python3 -B tests/test_recovery_preflight.py -v
```
