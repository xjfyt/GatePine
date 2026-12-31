# 配置模型与混合站点

> **对应代码**
> - `src/model.rs` — 资源及 JSON 字段
> - `src/routing.rs`、`src/web.rs` — 选路、路径处理与请求分发
> - `src/runtime.rs`、`src/admin.rs` — 预览、资源准备、发布及恢复
> - `src/stream.rs`、`src/policy.rs` — 四层会话和 HTTP 策略
> - `examples/mixed-site.json` — 本机 HTTP、TCP、UDP 组合示例
>
> **维护提示** — 修改配置字段、匹配优先级、默认值、资源校验或示例端口时同步核对
> **最后验证** — 2026-12-31（macOS arm64 调试构建，独立回环实例实测预览、发布、三项 HTTP 请求、TCP 与 UDP 回包、恢复版本 0）

## 一、配置的提交单位

[混合站点示例](../../examples/mixed-site.json)是一份完整的 `Config`。控制台和管理 API 共用该模型。实例从数据目录的 `gateway.db` 恢复已发布版本，直接编辑示例文件不会改变运行状态。

**每次发布都会替换整份配置。** 在已有实例上应先读取 `GET /admin/v1/config`，以响应中的 `config` 为基础合并修改，保留其他站点的所有资源。字段名使用小驼峰，未知字段会导致解析失败。缺省的集合按空集合处理，遗漏整组资源可能导致它们被移除。

| 根字段 | 用途 | 主要引用 |
|---|---|---|
| `listeners` | 入口地址、端口、协议和连接上限 | HTTPS 的 `certificateIds` 指向证书 |
| `services` | 上游协议、节点列表、超时和健康检查 | 每个 `endpoints` 节点提供 `host` 与 `port` |
| `routes` | 选择入口、匹配请求并指定动作 | `listenerId` 指向入口，代理的 `serviceId` 指向服务，`policyIds` 绑定策略 |
| `certificates` | 已导入的证书及私钥文件引用 | `certFile` 和 `keyFile` 相对数据目录的 `certs/` 解析 |
| `policies` | 内置访问控制、配额、请求与响应处理 | 多条 HTTP 路由可以复用一个策略 ID |

同类资源的 `id` 需唯一，限 1 至 64 个 ASCII 字母、数字、点、下划线或连字符，不能单独使用 `.` 或 `..`。重命名要在同一份配置内修改所有引用。准备发布时检查字段、重复项、协议兼容性、目录、证书及新增监听端口。即使预览成功，也要分别确认上游可用性与容器端口映射。

## 二、监听器与上游

入站协议与回源协议分开配置。监听地址 `bind` 使用本机 IPv4 或 IPv6 地址，`port` 填 1 至 65535 的整数。仅需本机访问时使用回环地址。容器内的 `127.0.0.1` 指向容器本身，使用宿主机端口映射时要同时调整容器内监听地址和宿主机发布范围。

| `listeners[].protocol` | 可用动作与上游 | 配置重点 |
|---|---|---|
| `http`、`https` | `proxy` 到 `http`、`https`、`h2c`，或 `static`、`redirect` | `https` 在网关终止 TLS，需要 `certificateIds`，其他协议不得绑定入口证书。明文 HTTP/2 上游选 `h2c` |
| `tcp` | `proxy` 到 `tcp` | 按监听入口选定目标，不填域名、HTTP 路径或方法 |
| `tls` | `proxy` 到 `tcp` | 透传 TLS，必须填写 `host`，按可见 SNI 匹配或使用 `*`。实际握手和证书由上游负责 |
| `udp` | `proxy` 到 `udp` | 按来源保留回包映射。同一地址的 TCP 和 UDP 可用相同数字端口 |

`maxConnections` 为单监听上限。设为 0 时 TCP 类入口只受实例总上限约束，UDP 每个入口默认最多 1024 个会话。实例总上限默认 8192，可用 `--max-connections` 调整。每个服务需要 1 至 256 个不同的主机与端口组合。四层路由 `idleSeconds` 为 0 时，TCP 和 TLS 使用 300 秒，UDP 使用 30 秒。

| 服务字段 | 省略时的行为 | 调整建议 |
|---|---|---|
| `endpoints[].weight`、`backup` | 权重 0 按 1 处理，默认主节点 | 权重最大 1000，主节点间按权重轮询。没有可用主节点时才选备用节点 |
| `healthPath` | 空值关闭主动检查 | HTTP 填以 `/` 开头的健康端点路径，TCP 填 `tcp` 检查建连，UDP 必须留空 |
| `timeoutMs`、`retries` | 30,000 毫秒，额外重试 0 次 | 超时上限 3,600,000 毫秒，最多重试 5 次。HTTP 各次尝试共用等待响应头的预算，仅允许符合条件的无正文请求重试。四层只在连接建立阶段尝试其他节点 |
| `preserveHost`、`serverName` | 默认使用目标节点的主机信息 | HTTPS 可用 `serverName` 指定证书校验名与 SNI。开启 `preserveHost` 时保留客户端 Host，实际连接地址仍由节点决定 |

## 三、路由与策略

普通 HTTP 请求先选监听器，再按精确域名、单标签通配域名、默认域名 `*` 的顺序选站点。例如 `*.example.com` 只覆盖一个子域名层级。站点一旦确定，未命中本域名下的路径或条件时返回 404。

1. `pathPrefix` 按完整路径段匹配。除 `/` 本身外不能以斜杠结尾。最长的匹配前缀优先。`/api` 匹配自身及 `/api/orders`，不会匹配 `/apix`。
2. `methods` 是允许的大写方法列表，`headers` 与 `query` 是键值映射，三者各限 32 项。查询参数按表单 URL 编码解码后精确匹配。只要填写了多个条件就须同时满足。同名受检请求头或查询参数出现多次时，相应条件不命中。
3. 同前缀下先比较条件数量，非空方法列表算一项，每个请求头和查询键各算一项。再比较 `priority`，较大者优先。同级可能同时命中的规则会阻止发布，需明确区分条件或优先级。
4. `stripPrefix: true` 去掉匹配前缀，结果为空时使用 `/`，查询串保留。请求路径中的重复斜杠、点段和编码分隔符会被拒绝。

| 动作 | 关键字段和响应 |
|---|---|
| `proxy` | 使用 `serviceId` 选择服务。后端返回的 404 会传给客户端，不会再转到前端首页 |
| `static` | `mount` 是数据目录中 `sites/` 下的相对目录。Unix 上只读访问，禁止隐藏目录和符号链接，仅接受 GET 与 HEAD |
| `redirect` | `redirect` 指定站内绝对路径或 HTTP(S) 网址，响应为 307 |

开启 `spa` 后，文件缺失、末段不含点号且 `Accept` 显式接受 `text/html` 时可返回挂载根目录的 `index.html`。给资源目录单独配置更长前缀并关闭 `spa`，可以让浏览器正确收到资源缺失错误。

单条 HTTP 路由最多绑定 16 项策略。`allowIps` 支持 IP 与 CIDR，多项策略都必须放行。`ratePerSecond` 按策略 ID 共享窗口。`maxBodyBytes` 取非零上限中的最小值。`apiKeyEnv` 只填以 `GATEPINE_KEY_` 开头的环境变量名，业务请求经 `X-API-Key` 验证，变量缺失时返回 503。`corsOrigin` 接受一个规范来源或 `*`。`requestHeaders` 与 `responseHeaders` 只允许修改非受保护的头。不要将密钥正文写入配置、发布说明或审计详情。

## 四、在独立实例复现示例

示例使用 macOS 或 Linux 上的本机进程，只监听回环地址。先确认 9080、8080、9000/TCP 和 9000/UDP 可用。在仓库根目录使用已构建的调试二进制启动临时数据目录。

```bash
DEMO_DIR="$(mktemp -d)"
mkdir -p "$DEMO_DIR/sites/portal/assets"
printf '%s\n' '<h1>GatePine demo</h1>' > "$DEMO_DIR/sites/portal/index.html"
printf '%s\n' 'console.log("GatePine")' > "$DEMO_DIR/sites/portal/assets/app.js"
./target/debug/gatepine --data-dir "$DEMO_DIR"
```

在本机打开 `http://127.0.0.1:9080` 初始化管理账号。进入“系统 → 访问密钥”，为本次试用创建一个临时的 `operator` 密钥，勾选读取配置和发布与回滚。在另一终端准备测试上游。HTTP 可在独立的临时目录用以下命令提供一个测试文件。TCP 和 UDP 需要分别在 9200/TCP 和 9100/UDP 运行能返回数据的测试服务。

```bash
ORIGIN_DIR="$(mktemp -d)"
printf '%s\n' 'orders origin' > "$ORIGIN_DIR/orders"
python3 -m http.server 18080 --bind 127.0.0.1 --directory "$ORIGIN_DIR"
```

通过管理 API 读取当前版本，仅在新实例确认为 0 时使用下列命令生成请求体。需要安装 `jq`。输出中的 `config` 就是示例文件，不包含证书和凭据。

```bash
jq '{baseRevision:0,config:.,reason:"发布本机混合站点"}' examples/mixed-site.json
```

用具有发布权限的管理身份，先把该请求体交给 `POST /admin/v1/preview`，核对 `changes` 和 `warnings`，再将相同请求体交给 `POST /admin/v1/publish`。以下 Python 示例仅连接本机演示实例。在仓库根目录运行，通过终端输入演示实例的访问密钥，完成后及时撤销。

```bash
python3 - <<'PYTHON'
import getpass, http.client, json, pathlib
token = getpass.getpass("演示实例访问密钥 ")
headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json"}

def api(path, payload=None):
    conn = http.client.HTTPConnection("127.0.0.1", 9080, timeout=10)
    try:
        conn.request("POST" if payload else "GET", "/admin/v1/" + path, payload, headers)
        response = conn.getresponse()
        body = response.read().decode()
        if response.status != 200:
            raise SystemExit(f"{response.status} {body}")
        return json.loads(body)
    finally:
        conn.close()

if api("config")["revision"] != 0:
    raise SystemExit("只允许空白演示实例")
config = json.loads(pathlib.Path("examples/mixed-site.json").read_text(encoding="utf-8"))
payload = json.dumps({"baseRevision": 0, "config": config, "reason": "发布本机混合站点"})
print(api("preview", payload))
if getpass.getpass("核对预览后输入 yes 发布，其他输入取消 ") == "yes":
    print("当前版本", api("publish", payload)["revision"])
PYTHON
```

成功后版本号为 1。收到 409 时重新读取当前版本并核对差异，不能直接覆盖。如果端口已占用、挂载目录不存在或证书无效，应先修正条件再预览。

```bash
curl --noproxy '*' --resolve demo.example.com:8080:127.0.0.1 'http://demo.example.com:8080/api/orders?page=2'
curl --noproxy '*' --resolve demo.example.com:8080:127.0.0.1 -H 'Accept: text/html' http://demo.example.com:8080/apix
curl --noproxy '*' --resolve demo.example.com:8080:127.0.0.1 -I http://demo.example.com:8080/assets/missing.js
```

| 测试请求 | 预期结果 |
|---|---|
| `/api/orders?page=2` | 命中 `api`，后端收到 `/orders?page=2`，正文为 `orders origin` |
| `/apix` 并接受 HTML | 命中 `site`，返回演示首页 |
| `/assets/missing.js` | 命中 `assets`，返回 404 |
| 连接 127.0.0.1 的 9000/TCP | `queue-in` 转给 9200/TCP |
| 向 127.0.0.1 的 9000/UDP 发送报文 | `metrics-in` 转给 9100/UDP，响应通过原入口回传 |

测试结束后停止演示实例和测试上游。需要在线恢复初始空配置时，只对这个演示实例调用 `POST /admin/v1/rollback`，传入 `{"baseRevision":1,"revision":0,"reason":"结束演示"}`。恢复会产生新版本 2，原发布记录仍可查询。
