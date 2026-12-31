# HTTPS 证书签发与轮换

> **对应代码**
> - `scripts/renew.py` — 离线检查、外部 Certbot 编排和带版本条件的发布
> - `src/tls.rs` — 证书导入、状态、域名与握手选择
> - `src/tls/renewal.rs` — 按证书 ID 读取和校验任务报告
> - `scripts/clients/pebble.py`、`scripts/clients/pebble_guest.py` — 本机容器中的 HTTP-01 端到端演练
> - `tests/test_renew.py` — 定时检查、模拟管理接口与本地 TLS 回归
> - `deploy/systemd/gatepine-renew@.service` — Linux 单域名 HTTP-01 进程模板
> - `scripts/clients/watch_rotation.py`、`tests/test_renew_acme.py` — 定时检查、密钥替换、内网签发选项和信任边界
>
> **维护提示** — 证书目录、管理权限、版本或 Certbot 参数变化时核对
> **最后验证** — 2027-01-01（Linux x86_64 在临时隔离环境验证真实小时周期、管理密钥换发、自有测试 CA 的 HTTP-01 签发及回滚。未向公网申请证书或安装常驻服务）

## 一、确定使用方式

使用 Python 3.9 及以上版本在运维机运行脚本。默认离线检查参数和适用的本地证书文件，不调用 Certbot。指定自定义 ACME 目录时，离线模式只检查参数。仅明确添加 `--apply` 才允许联网及发布。缺省运行一次。可用 `--watch` 在同一进程内定时检查，或通过宿主机的调度程序执行单次任务。

| 来源 | 适用场景 | 运行前准备 |
|---|---|---|
| `pem` | 已有签发程序、外部 Certbot 或只提供 PEM 的私有 CA | 同一目录的 `fullchain.pem` 和未加密的 `privkey.pem`，限制读取权限 |
| `webroot` | 签发机构可访问 HTTP 挑战入口 | 安装 Certbot，配置只读挑战目录和 HTTP 80 路由 |
| `dns` | 通配符或无法开放 HTTP 挑战入口的域名 | 安装 Certbot 与对应 DNS 插件，准备仅有必要权限的凭据文件 |

[Certbot 稳定版使用说明](https://eff-certbot.readthedocs.io/en/stable/using.html)给出了证书命名、路径和续签选项。[Let's Encrypt 验证方式](https://letsencrypt.org/docs/challenge-types/)说明了 HTTP-01 和 DNS-01 对域名、网络的要求。这里使用外部 Certbot 的 `certonly --keep-until-expiring` 模式，由 Certbot 决定是否需要重新签发。GatePine 镜像无需安装 Certbot。内网 CA 提供 ACME 目录时，按第九节指定服务和信任根。

## 二、检查和替换同一 ID

先使用实际访问域名在内存中做 TLS 握手，校验私钥匹配、信任链、域名和有效期。信任私有 CA 时添加 `--ca-file` 指定根证书文件。以下示例使用虚构域名与运维机路径。

```bash
python3 scripts/renew.py --id portal --sni portal.example.com \
  --pem-dir /srv/certs/portal
```

实际发布前，在控制台创建独立的管理员[访问密钥](../10-developer-api/02-access-keys.md)，勾选读取配置、发布与回滚、导入证书，由运维系统存入仅属主可读的文件。脚本接受 `--token-file` 或 `GATEPINE_TOKEN`，不要将令牌直接写入命令行、定时任务正文或仓库。留意访问密钥自身的到期和撤销。管理地址默认 `http://127.0.0.1:9080`，远程访问只接受 HTTPS 源地址。可用 `--admin-ca` 追加管理端信任根。

```bash
python3 scripts/renew.py --id portal --sni portal.example.com \
  --pem-dir /srv/certs/portal --token-file /run/secrets/gatepine-token \
  --connect 127.0.0.1 --port 8443 --apply
```

`--connect` 和 `--port` 应直达本次发布的 GatePine 实例，避开 CDN 和其他 TLS 终止节点。脚本用 `--sni` 传入的具体域名验证该地址。一个 ID 可被多个监听器引用，轮换同时影响所有引用，脚本仅核验命令指定的一个入口。其余入口应另行探测。

## 三、首次使用 HTTP-01

Certbot 在宿主机的 `/srv/acme` 写入挑战文件。**只把其中的挑战子目录挂载给网关**。静态文件服务拒绝隐藏目录，路由需要去掉完整验证前缀。切勿将证书、账户目录或私钥放入此挂载。

1. 在容器启动前执行 `mkdir -p /srv/acme/.well-known/acme-challenge`，确保 Certbot 可写，网关用户可读取挑战文件。
2. 在 Compose 的 `services.gatepine` 下追加以下映射。保留数据卷和管理端口，已有同一映射时无需重复添加。确保宿主端口可用并按运维流程重建容器。

```yaml
ports:
  - "80:8080/tcp"
volumes:
  - /srv/acme/.well-known/acme-challenge:/data/sites/acme:ro
```

3. 创建 HTTP 监听器 `web`，地址 `0.0.0.0:8080`。在每个待签域名的路由下添加下列规则并发布。不要为该规则配置鉴权、SPA 回退或重定向。从签发机构的验证网络确认 TCP 80 可以到达此入口，检查域名的 A 和 AAAA 记录。

```json
{
  "id": "portal-acme",
  "listenerId": "web",
  "host": "portal.example.com",
  "pathPrefix": "/.well-known/acme-challenge",
  "stripPrefix": true,
  "methods": ["GET", "HEAD"],
  "action": "static",
  "mount": "acme",
  "spa": false
}
```

4. 在挑战目录放入一个临时无敏感信息的探测文件。确认自有域名的 `http://portal.example.com/.well-known/acme-challenge/probe` 能原样读取对应的 `/data/sites/acme/probe`，然后移除探测文件。
5. 对现有证书轮换使用下面的离线参数检查。仅在有权签发、接受 CA 服务条款并完成入口核验后添加 `--apply`。没有本地证书时离线模式只检查参数。

```bash
python3 scripts/renew.py --source webroot --webroot /srv/acme \
  --domain portal.example.com --sni portal.example.com --id portal \
  --email admin@example.com --agree-tos --token-file /run/secrets/gatepine-token \
  --connect 127.0.0.1 --port 8443
```

初次绑定新证书时加 `--listener web-tls` 指定现有 HTTPS 监听器。若尚未有该监听器，先确认已授权开放容器内的 8443 端口与对应宿主映射，再加 `--create-bind 0.0.0.0 --create-port 8443 --allow-warnings` 显式允许创建。该选项只创建 HTTPS 监听器并绑定证书，业务路由仍需在控制台配置。常规续签去掉创建参数和 `--allow-warnings`。

## 四、DNS-01 签发

脚本支持参数格式为 `--dns-<厂商>` 和 `--dns-<厂商>-credentials` 的插件，例如 [Certbot Cloudflare 插件稳定版](https://certbot-dns-cloudflare.readthedocs.io/en/stable/)。将上一节的 `--source webroot --webroot /srv/acme` 换成 `--source dns --dns-plugin dns-cloudflare --dns-credentials /run/secrets/dns.ini`。凭据文件应为仅属主可读，证书需要多个域名时逐一传入 `--domain`，通配符使用引号。保留完整的域名集合，避免 Certbot 修改证书覆盖范围。其他插件的专用选项请通过外部签发程序处理，再选择 PEM 模式。

## 五、自动续期

先完成首次签发、绑定及入口验收，再为每个证书 ID 启动一个独立的续期进程。请在 GatePine 以外的受信任运维账户下执行。以下是已有 HTTP-01 证书的持续模式，命令会立即进行首次检查。仅对自己管理的域名且已接受 CA 服务条款时使用。

```bash
python3 -u scripts/renew.py --watch --apply --id portal \
  --source webroot --webroot /srv/acme --domain portal.example.com \
  --sni portal.example.com --email admin@example.com --agree-tos \
  --token-file /etc/gatepine-renew/portal.token \
  --connect 127.0.0.1 --port 8443 \
  --interval-hours 12 --renew-before-days 30
```

- 每轮从管理 API 读取已绑定证书的实际到期时间。默认剩余时间不超过 30 天才进入轮换窗口，允许 1 至 90 天。窗口外无需调用 Certbot 或读取候选私钥。Certbot 仍按自己的更新策略决定是否签发，脚本不会强制签发。
- 自动模式不创建或重新绑定监听器，也不能绕过预览警告。指定 `--listener` 可约束到某一个已绑定入口。证书丢失、域名不匹配、有效期无法确认、候选证书未延长有效期，都会中止本轮。Certbot 的所有 `--domain` 须与已绑定证书的域名集合一致，候选证书必须覆盖全部原有名称。
- 完成后等待 12 小时再检查，可设为 1 至 24 个整小时。每轮串行运行，失败后输出错误并按相同间隔重试，不会连续触发签发。收到 SIGINT 或 SIGTERM 后停止等待，已开始的发布和必要回滚完成后退出。
- 持续模式必须指定 `--token-file`。该文件应限制为 0400 或 0600，使用普通文件，避免软链接。每轮重新打开，可原子替换已轮换的访问密钥。请按访问密钥的独立有效期安排更换，监控日志里的 401、403 和到期预警。
- 使用现有 Certbot 定时器或由其他程序负责签发时，改用 `--source pem --pem-dir /srv/certs/portal`，去掉 Certbot 专用选项。此模式只会同步已有 PEM 文件。避免同时运行多个签发任务。使用外部调度器时去掉 `--watch`，保留 `--apply --renew-before-days 30`。若希望签发后立即同步，单次 PEM 同步可同时去掉到期门槛。

持续模式将每轮结果输出到日志，收到停止信号后正常退出。单次运行使用以下退出码。

| 退出码 | 运维处理 |
|---|---|
| 0 | 检查通过或签发参数可用。只有带 `--apply` 的运行会尝试部署 |
| 1 | 操作失败，检查管理 API、证书、入口、Certbot 日志与发布状态 |
| 2 | 所检查证书链的最早到期时间剩余整日数少于 `--warn-days`，默认 14 天，或启动参数错误。以错误信息区分 |

## 六、可选续期报告

需要从控制台查进度时，给带 `--apply` 的单次命令或持续任务增加 `--status-dir`。报告只用于观测，网关不会读取它来签发、加载或回滚证书。默认不写报告。每个实例分别准备一个专用目录，避免同一证书 ID 在不同网关间串用。

1. 在 POSIX 主机的本地文件系统预建绝对路径目录，例如 `/var/lib/gatepine-renew/status`。目录由续期账户持有，不允许组或其他人写入，最后一级不能是软链接。建议权限 0750，设置受控读组，必要时设置目录的组继承或让续期进程以该组运行。报告权限 0640，网关需具备目录遍历和文件读取权限。不要把令牌、Certbot 目录和证书私钥放进报告目录。
2. 网关进程设置 `GATEPINE_RENEWAL_DIR` 指向该目录。容器使用整个目录的只读挂载，例如 `/var/lib/gatepine-renew/status:/run/renewal:ro` 并在容器内设置 `GATEPINE_RENEWAL_DIR=/run/renewal`。单独挂载某个文件会错过原子替换。若采用下一节的 systemd 模板，需要在服务副本里为命令追加 `--status-dir /var/lib/gatepine-renew/status`，并将同一目录加入服务的 `ReadWritePaths`。
3. 按现有签发来源运行一个任务。下例只同步外部系统提供的 PEM，需事先完成该证书的首次绑定。

```bash
python3 -u scripts/renew.py --id portal --sni portal.example.com \
  --pem-dir /srv/certs/portal --watch --apply \
  --token-file /etc/gatepine-renew/portal.token --port 8443 \
  --status-dir /var/lib/gatepine-renew/status
```

在管理端 `GET /admin/v1/certificates` 的同 ID 条目中核对 `renewal`。字段缺失代表未启用报告读取，`unavailable` 代表该证书尚无报告、读取失败或格式异常。证书文件、续期任务、实际握手应分别核对。[Certbot 续期指南](https://eff-certbot.readthedocs.io/en/stable/using.html#renewing-certificates)说明 `certbot renew` 在无需更新时也可以成功退出。即使脚本检查通过，也不能据此认定 CA 签发了新证书。

| `status` | 本轮证据与操作 |
|---|---|
| `checking` | 已开始，未写入终态。若长时间无变化，请检查进程是否退出、存储是否可写以及发布历史 |
| `not_due` | 管理 API 元数据仍在轮换窗口外。本轮没有请求签发或连接 TLS 入口 |
| `unchanged` | 已绑定且入口真实握手的叶证书与本地候选相同，跳过发布 |
| `deployed` | 候选配置已发布且指定入口的真实 TLS 握手核验成功 |
| `failed` | 本轮失败，依据下表和本机日志排查。旧成功时间不代表当前已恢复 |

报告使用 `<证书 ID>.json`，每份不超过 1 KiB。固定字段为 `version=1`、`id`、`status`、`attemptedAt` 和 `warning`。时间用 UTC 秒，格式为 `2027-01-01T00:00:00Z`。`warning=true` 仅表示检查完成后剩余整天数低于预警门槛。可选 `lastSuccessAt` 记录最后一次成功检查，含窗口外跳过和预警。`lastVerifiedAt` 仅在入口握手成功时更新。可选 `revision` 标识本轮确认的配置版本，已回滚时记录恢复后版本。对照当前版本判断期间是否又有变更。

持续任务在本轮结束后写入预计 `nextCheckAt`，失败也按相同间隔重试。控制台对超过计划时间 30 分钟仍无更新或检查持续超过 30 分钟的任务提示逾期。检查外部调度、进程、挂载和时钟。停止任务不会删除已有记录。单次命令无法推断外部定时器的计划，不写下次检查时间。

| 失败时的 `errorCode` | 处理 |
|---|---|
| `access`、`metadata` | 核对密钥文件及权限、API 连通性、绑定、域名、有效期与配置版本 |
| `issue`、`inspect` | 检查 ACME CA 文件、Certbot 本地日志、挑战、候选链、私钥匹配、有效期和域名 |
| `import`、`preview`、`publish` | 核对证书导入、预览警告、发布冲突和当前版本。返回丢失时先查历史 |
| `tls_rollback` | 新版本入口验证失败，已确认发布恢复配置，仍要复核实际握手 |
| `rollback_unconfirmed` | 入口验证失败且回滚结果不确定，立即核对当前证书、版本和其他发布者的变动 |

任务按证书 ID 获取非阻塞互斥锁，持有到本轮结束。不同 ID 可并行，网关发布仍受配置版本保护。使用同目录临时文件与 [Python 原子替换](https://docs.python.org/3/library/os.html#os.replace)。锁文件保持在目录中，运行中不要手动删除。报告不保存路径、访问密钥、私钥、邮箱、域名列表和远端错误。参数校验、锁冲突、目录或旧报告异常会在联网前停止本轮，已有记录不变。若终态写入失败，操作本身可能已生效，先核对历史和实际入口，再排查空间、权限与报告文件。停用时移除脚本参数与网关环境变量，保留现有证书。

## 七、Linux 服务部署示例

[systemd 模板](../../deploy/systemd/gatepine-renew@.service)适用于单域名 HTTP-01。实例名对应证书 ID。下例使用 `portal`，将管理入口和 TLS 实例部署在同一台宿主机。单元参考 [systemd.service](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html) 与 [systemd.exec](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html)。仓库不会安装、启用或注册服务。

1. 准备无登录权限的 `gatepine-renew` 用户和同名组。确保该账户可执行 Python 3.9 以上版本、Certbot，并能在已有的 `/srv/acme/.well-known/acme-challenge` 写入验证文件。仅给网关读权限。先确认第三节的 HTTP-01 路径能从外部读取。
2. 将脚本以管理员所有、服务账户只读方式部署到 `/opt/gatepine/scripts/renew.py`。将[环境示例](../../deploy/systemd/portal.conf.example)保存为 `/etc/gatepine-renew/portal.conf`，替换实际域名、邮箱和端口。使用凭据管理工具创建 `/etc/gatepine-renew/portal.token`，属主为服务账户，权限 0600。环境文件中禁止写入访问密钥。
3. 该服务使用独立的 `/var/lib/gatepine-renew/portal` 状态目录。首次签发时也要使用该账户，并传入相同的 `--config-dir /var/lib/gatepine-renew/portal/config --work-dir /var/lib/gatepine-renew/portal/work --logs-dir /var/lib/gatepine-renew/portal/logs`。若已有其他账户维护同域名的签发记录，优先采用第五节的 PEM 同步方式。
4. 模板包含 `--agree-tos`。确认有权接受 CA 条款且已接受，并核验路径和端口后，再由部署人员将模板复制到 `/etc/systemd/system/` 并执行以下命令。

```bash
systemd-analyze verify /etc/systemd/system/gatepine-renew@.service
systemctl daemon-reload
systemctl enable --now gatepine-renew@portal.service
journalctl -u gatepine-renew@portal.service -n 50
```

查看日志里的首次检查结果。若要停用，执行 `systemctl disable --now gatepine-renew@portal.service`。停用保留既有证书与配置。其他平台可直接使用第五节的前台进程。

## 八、版本保护与异常恢复

脚本取当前配置和版本，已在线提供相同叶证书时跳过发布。其他情况导入到新的不可变文件，替换配置中的同 ID 引用，再按读取到的版本预览和发布。预览失败不变更线上配置，但可能留下未引用的证书文件。不要直接覆盖历史证书或批量删除旧文件。

1. 发布响应丢失时只在下一版完整配置与本次提交一致时接管验证，不自动重发。
2. 切换后通过新 TLS 连接核验所见叶证书、域名和信任链。连续三次失败时按本次发布版本尝试回滚到原配置。
3. 如果期间另有发布、原证书失效或管理面不可用，回滚可能不能完成。立即检查实际握手结果与发布历史，勿覆盖他人的更新。配置回滚不会撤销 CA 签发、DNS 变化或 Certbot 文件更新。

安装 OpenSSL 命令并构建网关后，可运行下列命令复核挑战文件映射、签发参数、访问密钥、重复发布跳过和失败回滚。测试在临时目录生成证书，使用回环地址，不访问公网 CA。省略 `GATEPINE_TEST_BINARY` 将跳过真实网关集成测试。

```bash
GATEPINE_TEST_BINARY=target/debug/gatepine python3 -B -m unittest discover -s tests -p test_renew.py
```

## 九、使用内网 ACME 服务

仅在 `webroot` 或 `dns` 模式下指定受信任的签发机构。脚本将 `--acme-directory` 的完整 HTTPS 目录地址交给 Certbot 的 `--server`。未指定该参数时，沿用 Certbot 原有选择。更换机构前确认授权、服务条款、域名和挑战方式。

指定自定义服务时必须同时传入 `--config-dir`，为该机构准备独立的 Certbot 配置目录。禁止使用默认的 `/etc/letsencrypt`。脚本无法判断其他目录的历史用途，请人工核对账户和签发记录，建议一并分开工作目录与日志目录。

| 文件参数 | 谁校验什么 |
|---|---|
| `--acme-ca-file` | 仅指定 `--acme-directory` 后可用。Certbot 验证 ACME 服务的 HTTPS 证书 |
| `--ca-file` | 续期脚本验证候选证书链和 GatePine 业务入口的 TLS 握手 |
| `--admin-ca` | 续期脚本通过 HTTPS 访问管理 API 时验证管理端证书 |

三个文件均填运维机上的 PEM 信任根路径，按需提供。根据 [Certbot 5.12.1 自定义 ACME 服务说明](https://eff-certbot.readthedocs.io/en/stable/using.html#changing-the-acme-server)，脚本只在调用 Certbot 的子进程环境中用 `--acme-ca-file` 设置 `REQUESTS_CA_BUNDLE`，覆盖该进程内 Requests 默认使用的信任根。若 DNS 插件也使用 Requests，证书包需同时覆盖插件访问的服务。此设置不会更改系统信任库或对另行启动的定时器生效。

以下示例对已绑定证书做离线参数检查。替换示例域名和路径，核实第三节的挑战路由后再执行。目录地址可能出现在 Certbot 日志和进程参数中，勿在路径中放置密钥。

```bash
python3 scripts/renew.py --id portal --source webroot --webroot /srv/acme \
  --acme-directory https://acme.example.org:8443/directory \
  --acme-ca-file /etc/gatepine/acme-root.pem \
  --config-dir /var/lib/gatepine-renew/internal/config \
  --work-dir /var/lib/gatepine-renew/internal/work \
  --logs-dir /var/lib/gatepine-renew/internal/logs \
  --domain portal.example.org --sni portal.example.org \
  --email admin@example.org --agree-tos --token-file /etc/gatepine-renew/portal.token \
  --ca-file /etc/gatepine/site-root.pem --connect 127.0.0.1 --port 8443
```

- 目录地址最长 1024 字符。以小写 `https://` 开头，主机填 ASCII 域名、点分十进制 IPv4 或带方括号的 IPv6，可带 1 至 5 位十进制端口，范围 1 至 65535。目录路径必须非根，只用英文字母、数字和 `/ . _ ~ -`，不含连续斜杠、`.` 或 `..` 路径段。禁止凭据、查询串、片段和百分号编码。
- 自定义服务的 Certbot 配置目录和 ACME 信任根文件均使用最长 512 字符的绝对路径，限英文字母、数字、空格和 `/ . _ -`。避开空段、纯空格段、`.`、`..`、末尾斜杠及末尾空格。离线检查不会读取证书、检查目录实际指向或探测服务。
- 先确认签发和发布授权，再追加 `--apply` 执行一次。脚本检查配置目录实际指向，拒绝指向默认目录的链接。若提供 ACME 信任根，脚本会先检查文件能否读取和解析，失败时停止本轮。检查通过也须核对签发结果、版本和业务入口。若失败，按第六节区分签发与入口验证错误，按第八节核对是否需要恢复。
- 续期命令沿用同一套目录及信任根，按第五节加 `--watch` 和到期条件。切回原机构时恢复对应的参数、账户及签发目录，再核对已绑定证书。切换签发机构不会自动更新客户端的信任根。

## 十、在独立目录实测续期进程

在 Linux 或 macOS 上先构建网关，准备 Python 3.9 以上版本与 OpenSSL。以下命令只用临时目录、回环监听、自签证书和本次初始化的身份，不使用部署目录或公有签发服务。结束后应看到 `PASS` 和测试类型。第二条命令需要约一小时，运行时不要同时启动另一份定时测试。

```bash
python3 -I -B scripts/clients/watch_rotation.py --binary target/release/gatepine
python3 -I -B scripts/clients/watch_rotation.py --binary target/release/gatepine --wait-one-hour
```

第一轮启动时证书仍与入口一致，应记录 `unchanged`。脚本轮换管理密钥、检查旧密钥已失效，并备妥有效期更长的同域名证书。快速模式主动重启检查器，按小时模式等待同一检查进程到达下一周期。第二轮应记录 `deployed`，业务 TLS 叶证书与新文件一致。最后按原临时目录重启网关和检查器，确认 `not_due`、下次检查时间和已验证时间，配置保持在版本 2。运行失败时先保留无凭据的错误阶段与退出码，核对本机端口与临时目录权限。

Linux x86_64 上已用 systemd 259 的一次性隔离服务分别运行快速模式与完整小时周期。使用动态非特权账户、独立回环网络、只读程序目录、独立临时目录、1 CPU 与 512 MiB 上限。核对管理密钥换发、进程信号退出与重启。

2027-01-01 完整小时演练使用发布构建（SHA-256 前缀 `9d2f746cabdc`）。首轮 0.2 秒返回 `unchanged`，版本 1。换发管理密钥与替换候选证书后，同一检查器从启动到第 3600.6 秒返回 `deployed`，版本 2。核对业务 SNI、证书指纹与部署回执后重启，0.2 秒返回 `not_due`，版本仍为 2。计时为本轮观测值。部署时仍需按第七节核对服务账户、目录映射与启动顺序。

## 十一、离线复核 HTTP-01 签发和入口回滚

需要联测 ACME 协议时，使用 [Let’s Encrypt 的测试服务 Pebble](https://github.com/letsencrypt/pebble)、Certbot 和本机已构建的 GatePine。Pebble 只作测试签发机构。演练固定域名 `portal.example.test`，不向公有 CA 请求证书，不接收实际站点或密钥。测试程序不会拉取镜像。准备本机 Docker Unix 套接字、同架构 Linux ELF 网关和下列已缓存可信镜像。支持 tmpfs 的 Docker local 卷驱动用于临时文件。

| 用途 | 缺省值 | 说明 |
|---|---|---|
| 运行网关 | `rust:trixie` | 提供兼容的动态库和 Shell。可通过 `--runtime` 指定本机版本 |
| 续期脚本 | `certbot/certbot:v5.8.0` | 需要 Python、OpenSSL 和 Certbot。可通过 `--certbot` 指定 |
| 模拟签发 | `ghcr.io/letsencrypt/pebble@sha256:0c81f05db371f436c97fb894bd6d2ab8fc9c8e2ce40f8bef8a8e15941bcd75ef` | 已验证 v2.10.3。仅从镜像读取 `/app`。可用 `--pebble` 指定匹配的本地镜像 |

```bash
python3 -B -m unittest discover -s scripts/clients -p test_pebble.py
python3 -B scripts/clients/pebble.py --binary target/release/gatepine
```

运行工具和网关以 UID 10001 在同一隔离回环网络内运行，不映射宿主端口。网关只读挂载挑战目录。测试证书、引导身份、轮换密钥和配置都仅用于临时实例。成功返回 `{"ok":true,"revision":7,"phases":10}`。遇到非零退出时按 `CHECK` 指示的阶段排查，不记录签发输出。中断后可用 `docker ps -a --filter label=org.gatepine.gp14` 和 `docker volume ls --filter label=org.gatepine.gp14` 检查残留，核对实例标签再清理。

| 阶段 | 预期结果 |
|---|---|
| 挑战失败、首次签发 | 错误挂载不应生成配置。校正挑战路由后签发，版本 3 的真实 TLS 叶证书匹配 |
| 入口已一致、未到期 | 重复检查及未进入续期窗口都不发布 |
| 信任不匹配、挑战失败 | 暂停替换，原证书仍可用 |
| 并发改动 | 签发期间独立更新路由备注为版本 4，旧基线预览应失败 |
| 入口探测失败、再次替换 | 故意使用未监听的验证端口，版本 5 自动回滚为 6，证书及备注恢复。修正后版本 7 握手应看到新证书 |
| 撤销密钥 | 拒绝再次读取配置，不改变入口 |

2027-01-01 在隔离 Linux x86_64 主机上验证了上述十个阶段和七项宿主脚本单测。该结果覆盖合成域名与独立测试 CA。真实站点仍需单独核对公网可达性、私有签发策略、DNS 插件、速率限制和证书服务条款。
