# 从 Nginx 或 Higress 生成迁移草案

> **对应代码**
> - `scripts/migrate.py` — 离线解析与迁移报告
> - `src/model.rs` — 配置字段及默认值
> - `tests/test_migrate.py` — 最小输入、跳过条件和命令行回归
> - `tests/test_migrate_nginx.py` — HTTP 与四层代理、来源规则与配置上限
> - `tests/test_migrate_higress.py` — 路由动作、冲突与分页
> - `tests/test_migrate_runtime.py` — 隔离实例预览、发布与请求回放
>
> **维护提示** — 修改匹配规则、服务源、静态挂载、命令行参数或配置字段时更新
> **最后验证** — 2027-01-01

## 一、先检查报告

在仓库根目录用 Python 3.9 或更高版本运行。工具只读取明确指定的 UTF-8 文件，每个文件最大 8 MiB。它不执行源指令、不展开 include、不访问服务、不读取证书文件、不向管理 API 提交配置。输出写往标准输出，主机名、地址、端口、网段和路径属于内部信息，建议仅在本机复核。

| 输出 | 含义 |
|---|---|
| `config` | 独立候选配置，只绑定 `127.0.0.1`。省略的字段由 Rust 补默认值 |
| `warnings` | 需要对比实际行为的差异，含来源位置与原因 |
| `skipped` | 无法可靠转换的输入项，附指令行号或从 1 开始的数组序号 |

退出码 0 表示没有跳过项，仍要检查警告。退出码 1 表示部分或全部跳过。退出码 2 表示输入错误，例如 JSON 重复字段或分页不完整。多个域名会展开成多条路由。当资源数量超限，或紧凑 JSON 草案接近管理请求的 8 MiB 上限时，工具会跳过整组新增项。实际预览还要计算现有配置和请求外层字段的大小。

**有跳过项时先补齐规则。** 例如受限的子路径被跳过后，请求可能进入根路径的兜底站点。请逐项核对后再试运行。

## 二、分析 Nginx 配置片段

可直接输入相互关联的 HTTP `upstream` 与 `server` 块。也可以按下方示例整理成 `http` 和 `stream`，每种最多一个，两者独立解析上游组名。使用外层块时，文件顶层只允许这两种块。块内仅接受 `upstream` 和 `server`，出现 `include` 或其他继承指令时跳过整个所属块。整理时单独记录原配置的全局、继承和外部依赖，迁移前逐项补齐。

### 1、网站和接口

把以下示例保存为 `site.conf`。将 `/srv/sites` 替换为源站点的共同父目录。参数 `--sites-root` 仅比较路径文本，需另行将静态文件复制到 GatePine 数据目录的 `sites/portal`，并确认不存在越界链接。

```nginx
http {
    upstream backend {
        server 192.0.2.8:8000 weight=2;
        server 192.0.2.9:8000 backup;
    }
    server {
        listen 8080;
        server_name demo.example;
        location /api/ {
            proxy_set_header Host $host;
            proxy_pass http://backend/internal/;
        }
        location /legacy { return 308 https://demo.example/current; }
        location / {
            root /srv/sites/portal;
            try_files $uri $uri/ /index.html;
        }
    }
}
```

```bash
python3 scripts/migrate.py nginx site.conf --sites-root /srv/sites
```

| 源配置 | 草案与复核重点 |
|---|---|
| `proxy_pass http://backend` | 保留路径，复核路径规范化与实际回源 Host |
| `proxy_pass http://backend/` | 配合 `location /api/` 去除 `/api` |
| `proxy_pass http://backend/internal/` | 示例的 `/api/orders?n=1` 回源到 `/internal/orders?n=1`。固定替换路径与 location 必须同时有尾斜杠或同时没有 |
| `proxy_set_header Host $host` | 新草案选择 `hostHeader.mode=requestName`。取已核对的客户端主机，去端口和末尾的点，转为 ASCII 小写。不补缺失主机。已发布的旧配置保持原样 |
| `proxy_set_header Host $http_host` | 使用旧的 `preserveHost=true`。HTTP/1 回源可能省略默认端口，依赖显式 `:80` 或 `:443` 时要做对照 |
| `proxy_set_header Host Origin.Example.Test:8443` | 使用 `hostHeader.mode=fixed` 和原值。转换器仅识别普通 DNS 名、IPv4 与方括号内纯十六进制和冒号组成的 IPv6，可跟 1 至 5 位有效数字端口。其他变量、混合表达式或特殊名称要手工处理 |
| `proxy_http_version 1.1` 和其他常用 `proxy_set_header` | 支持 X-Real-IP 的 `$remote_addr`，X-Forwarded-For 的 `$remote_addr`、`$proxy_add_x_forwarded_for` 以及 X-Forwarded-Proto 的 `$scheme`。来源头按直连 IP 重建，原转发链会被清除 |
| `location = /ready` | 仅支持明确分开的等号与规范绝对路径，转换为 `exactPath: true`。可使用固定反代、受支持的路径替换或固定跳转，允许与同名普通前缀共存 |
| 独立 `return` | 支持 301、302、303、307 和 308 的固定 HTTP(S) 绝对地址。地址仅含主机、可选端口及普通路径。站点级跳转不能混用 location |
| `root`、`index.html`、简单 `try_files` | 生成相对挂载路径，支持首页回退。复核缺失资源的 404、HTML 导航、目录首页和缓存行为 |

GatePine 按完整路径段匹配。请分别测试 `/api`、`/api/`、`/apix` 和带查询参数的请求，特别留意前缀本身是否会跳转、回源尾斜杠及默认站点。精确位置带非根尾斜杠、精确静态或内部跳转语义无法确认时跳过站点。精确位置也应核对大小写与路径规范化差异。正则、命名位置、变量目标、鉴权和未知指令等会令对应站点整体跳过。HTTPS 入口需重新导入证书并绑定域名。工具不运行 Nginx 配置检查，源行为参考 NGINX 在线文档的 [location](https://nginx.org/en/docs/http/ngx_http_core_module.html#location)、[proxy_pass](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_pass) 和 [return](https://nginx.org/en/docs/http/ngx_http_rewrite_module.html#return)。

新 Host 设置只影响请求。端点、证书校验名和 `healthHost` 仍需分别确认。请用[同端口回放](./10-rehearsal.md)核对默认端口、主机大小写和跳转。没有 `proxy_set_header Host` 时，特别注意原配置中上游组名与实际节点名可能不同。

### 2、TCP、UDP 与来源限制

以下示例可单独保存为 `stream.conf`，执行 `python3 scripts/migrate.py nginx stream.conf`。也可以追加到上文的 `site.conf` 外层，与 HTTP 站点一起生成草案。

```nginx
stream {
    upstream database {
        server 192.0.2.20:5432;
        server 192.0.2.21:5432 backup;
    }
    server {
        listen 15432;
        allow 127.0.0.1;
        allow 192.0.2.0/24;
        deny all;
        proxy_connect_timeout 1500ms;
        proxy_timeout 15m;
        proxy_pass database;
    }
    server {
        listen 1053 udp reuseport;
        proxy_timeout 20s;
        proxy_pass 192.0.2.53:53;
    }
}
```

1. 每个 server 支持一个固定 TCP 或 UDP 监听，目标可为固定主机与端口，或每个节点都声明端口的上游组。TCP 与 UDP 可共用端口，HTTP 和 TCP 在同一回环端口会冲突。TLS 终止、PROXY 协议、变量、Unix 套接字及特殊会话策略需另行处理。
2. `proxy_connect_timeout` 默认 60 秒，映射到服务的 `timeoutMs`，上限一小时。`proxy_timeout` 默认 10 分钟，映射到路由的 `idleSeconds`，须为整秒且最长一年。仅接受单个正整数，单位为 `ms`、`s`、`m`、`h` 或省略为秒。TCP 支持半关闭。请实测 UDP 会话保持、建连重试、超时和主备切换。草案不会复刻 `reuseport` 的进程调度。参见 [NGINX 四层代理](https://nginx.org/en/docs/stream/ngx_stream_proxy_module.html)。
3. HTTP 反向代理及四层服务可迁移 IP 或 CIDR。支持独立黑名单，以及先列拒绝例外、再列允许范围、以 `deny all` 收尾的白名单。Nginx [按顺序匹配来源规则](https://nginx.org/en/docs/stream/ngx_stream_access_module.html)，GatePine 的拒绝规则优先。无法按顺序等价转换的组合会跳过。静态站点的来源限制需手工配置访问策略。

## 三、分析 Higress 控制台 JSON

准备路由与服务源两个数组文件，或保留含 `data` 数组的完整分页结果。带分页信息时，`total` 必须等于数组长度。若提供 `pageNum`，其值应为 1。若提供 `pageSize`，它应为正整数且足够覆盖全部记录。多页导出先合并为单个对象数组。字段参考 Higress Console 主分支的[路由模型](https://github.com/higress-group/higress-console/blob/main/frontend/src/interfaces/route.ts)和[服务源模型](https://github.com/higress-group/higress-console/blob/main/frontend/src/interfaces/service-source.ts)，不同版本和插件需要人工比对。

```bash
python3 scripts/migrate.py higress routes.json --sources service-sources.json --port 8080
```

也可以把两个数组放在同一个 `bundle.json` 文件中，执行 `python3 scripts/migrate.py higress bundle.json`。下例创建回环 HTTP 入口，GET 请求的 `/api/orders` 会映射到静态服务源的 `/internal/orders`，POST 请求会收到 307 跳转。

```json
{
  "serviceSources": [
    {"name": "orders", "type": "static", "domain": "192.0.2.10:8123"}
  ],
  "routes": [
    {
      "name": "orders-api",
      "domains": ["demo.example"],
      "path": {"matchType": "PRE", "matchValue": "/api", "caseSensitive": true},
      "methods": ["GET"],
      "rewrite": {"enabled": true, "path": "/internal"},
      "services": [{"name": "orders.static", "port": 80, "weight": 100}]
    },
    {
      "name": "orders-redirect",
      "domains": ["demo.example"],
      "path": {"matchType": "PRE", "matchValue": "/api", "caseSensitive": true},
      "methods": ["POST"],
      "redirect": {"enabled": true, "status": 307, "url": "https://demo.example/orders"},
      "services": []
    }
  ]
}
```

- 进入同一域名和前缀的多条规则须明确指定互斥的方法集合。普通代理使用单个服务，来源可为 `static` 或 `dns`。静态地址取服务源中每个节点的实际端口，DNS 目标优先使用路由指定的服务端口，缺失时使用服务源端口。未指定回源协议时暂取 HTTP。
- 路径重写仅接收区分大小写的 `PRE` 普通前缀，原路径不能是根目录，原路径与目标都不带尾斜杠，目标允许单独的 `/`。不改写主机名。固定跳转的状态码与地址限制同上文 Nginx 跳转，不能同时指定上游或重写规则。
- 服务间灰度、注册中心、版本选择、请求头或查询匹配、启用的鉴权等插件和未知字段需手工处理。全局与域名级策略、外部 TLS 入口和凭据必须额外核对。

## 四、复核、试运行与恢复

先记录现有版本和入口。仅将已人工复核的 `config` 内容与目标实例当前配置合并，避免覆盖已有监听器、证书、策略及相同 ID 的资源。走管理端预览和模拟流程，再在隔离端口实测。源配置和静态文件保留至迁移验收完成。

1. 核对域名、监听端口、宿主映射、来源规则与服务协议，验证 TLS、Host、错误响应、回源路径、流量分配和上游身份。
2. 先切换一个低风险域名。若发现异常，恢复原入口或回退到已验证的历史版本。单独恢复证书、文件和宿主映射。
3. 第一条命令运行离线回归。若已有本机调试二进制，用第二条命令额外验证临时回环实例的预览、发布、HTTP 路径与跳转、TCP 半关闭、双向 UDP 和配置切换。测试使用合成配置，实际迁移仍需对照源站验证。

```bash
python3 -B -m unittest discover -s tests -p 'test_migrat*.py'
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" python3 -B -m unittest discover -s tests -p 'test_migrat*.py'
```
