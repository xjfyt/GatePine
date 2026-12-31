# HTTPS 证书签发与轮换

> **对应代码**
> - `scripts/renew.py` — 离线检查、外部 Certbot 编排和带版本条件的发布
> - `src/tls.rs` — 证书导入、状态、域名与握手选择
> - `tests/test_renew.py` — 模拟管理接口与本地 TLS 回归
>
> **维护提示** — 证书目录、管理权限、版本或 Certbot 参数变化时核对
> **最后验证** — 2026-12-31（本机网关验证挑战路径、真实 TLS 绑定与回滚。未向公网申请证书）

## 一、确定使用方式

使用 Python 3.9 及以上版本在运维机运行脚本。默认只检查本地文件，既不联网，也不调用 Certbot。仅明确添加 `--apply` 才允许联网及发布。脚本每次运行后退出，周期执行由宿主机调度。

| 来源 | 适用场景 | 运行前准备 |
|---|---|---|
| `pem` | 私有 CA、已有签发程序、外部 Certbot | 同一目录的 `fullchain.pem` 和未加密的 `privkey.pem`，限制读取权限 |
| `webroot` | 公网 HTTP 入口可用 | 安装 Certbot，配置只读挑战目录和 HTTP 80 路由 |
| `dns` | 通配符或仅内网提供业务服务的公开域名 | 安装 Certbot 与对应 DNS 插件，准备仅有必要权限的凭据文件 |

[Certbot 稳定版使用说明](https://eff-certbot.readthedocs.io/en/stable/using.html)给出了证书命名、路径和续签选项。[Let's Encrypt 验证方式](https://letsencrypt.org/docs/challenge-types/)说明了 HTTP-01 和 DNS-01 对域名、网络的要求。这里使用外部 Certbot 的 `certonly --keep-until-expiring` 模式，由 Certbot 决定是否需要重新签发。GatePine 镜像无需安装 Certbot。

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

3. 创建 HTTP 监听器 `web`，地址 `0.0.0.0:8080`。在每个待签域名的路由下添加下列规则并发布。不要为该规则配置鉴权、SPA 回退或重定向。外部 TCP 80 必须能到此入口，检查域名的 A 和 AAAA 记录。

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

## 四、DNS-01 与定时执行

脚本支持参数格式为 `--dns-<厂商>` 和 `--dns-<厂商>-credentials` 的插件，例如 [Certbot Cloudflare 插件稳定版](https://certbot-dns-cloudflare.readthedocs.io/en/stable/)。将上一节的 `--source webroot --webroot /srv/acme` 换成 `--source dns --dns-plugin dns-cloudflare --dns-credentials /run/secrets/dns.ini`。凭据文件应为仅属主可读，证书需要多个域名时逐一传入 `--domain`，通配符使用引号。保留完整的域名集合，避免 Certbot 修改证书覆盖范围。其他插件的专用选项请通过外部签发程序处理，再选择 PEM 模式。

经人工验证后，可将已核准的命令写入运维机专用脚本，由系统定时器每天执行。避免与另一套签发调度并发操作同一证书。若已使用 Certbot 自带定时器，推荐只调度 GatePine 的 PEM 同步，不再安排第二次签发。

| 退出码 | 运维处理 |
|---|---|
| 0 | 检查通过或签发参数可用。只有带 `--apply` 的运行会尝试部署 |
| 1 | 操作失败，检查管理 API、证书、入口、Certbot 日志与发布状态 |
| 2 | 候选叶证书剩余整日数少于 `--warn-days`，默认 14 天，或启动参数错误。以错误信息区分 |

## 五、版本保护与异常恢复

脚本取当前配置和版本，已在线提供相同叶证书时跳过发布。其他情况导入到新的不可变文件，替换配置中的同 ID 引用，再按读取到的版本预览和发布。预览失败不变更线上配置，但可能留下未引用的证书文件。不要直接覆盖历史证书或批量删除旧文件。

1. 发布响应丢失时只在下一版完整配置与本次提交一致时接管验证，不自动重发。
2. 切换后通过新 TLS 连接核验所见叶证书、域名和信任链。连续三次失败时按本次发布版本尝试回滚到原配置。
3. 如果期间另有发布、原证书失效或管理面不可用，回滚可能不能完成。立即检查实际握手结果与发布历史，勿覆盖他人的更新。配置回滚不会撤销 CA 签发、DNS 变化或 Certbot 文件更新。

安装 OpenSSL 命令并构建网关后，可运行下列命令复核挑战文件映射、签发参数、访问密钥、重复发布跳过和失败回滚。测试在临时目录生成证书，使用回环地址，不访问公网 CA。省略 `GATEPINE_TEST_BINARY` 将跳过真实网关集成测试。

```bash
GATEPINE_TEST_BINARY=target/debug/gatepine python3 -B -m unittest discover -s tests -p test_renew.py
```
