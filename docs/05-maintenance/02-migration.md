# 从 Nginx 或 Higress 生成迁移草案

> **对应代码**
> - `scripts/migrate.py` — 离线解析与迁移报告
> - `src/model.rs` — 配置字段及默认值
> - `tests/test_migrate.py` — 最小输入、跳过条件和命令行回归
>
> **维护提示** — 修改匹配规则、服务源、静态挂载、命令行参数或配置字段时更新
> **最后验证** — 2026-12-31

## 一、先检查报告

安装 Python 3.9 或更高版本，在仓库根目录运行。工具只读取明确指定的 UTF-8 文件，每个文件最大 8 MiB。它不执行源指令、不展开 include、不访问服务、不读取证书文件、不向管理 API 提交配置。输出写往标准输出，生成的主机名、端口和相对路径仍属内部信息，建议仅在本机复核。

| 输出 | 含义 |
|---|---|
| `config` | 符合 GatePine 配置字段约定的独立候选对象，默认仅绑定 IPv4 回环。省略的字段由 Rust 补默认值 |
| `warnings` | 需要对比实际行为的差异，含来源位置与原因 |
| `skipped` | 无法可靠转换的输入项，附指令行号或从 1 开始的数组序号 |

退出码 0 表示没有跳过项，仍要检查警告。退出码 1 表示部分或全部跳过。退出码 2 表示输入错误或分页不完整，需要修正输入重试。任一跳过项都可能改变其他路由的覆盖范围，特别是根路径的兜底行为。必须先补齐规则再试运行。

## 二、分析独立 Nginx 配置片段

从原配置中整理相互关联的顶层 `server` 和 `upstream` 块，保留要核对的继承指令另行审阅。整份 `http` 或 `stream` 配置、多个监听、TLS 站点与复杂规则需要手工迁移。下面示例使用虚构的上游与站点。

```nginx
upstream backend {
    server 192.0.2.8:8000 weight=2;
    server 192.0.2.9:8000 backup;
}
server {
    listen 8080;
    server_name demo.example;
    root /srv/sites/portal;
    location /api/ { proxy_pass http://backend/; }
    location / { try_files $uri $uri/ /index.html; }
}
```

将片段保存为 `site.conf`，执行以下命令。参数 `--sites-root` 指源站点的共同父目录，工具只比较路径文本。示例生成 `portal` 挂载，需另行把文件复制到 GatePine 数据目录下的 `sites/portal` 并确认不含越界链接。

```bash
python3 scripts/migrate.py nginx site.conf --sites-root /srv/sites
```

1. 代理地址无 URI 时保留路径。示例中 `/api/` 与末尾带斜杠的上游配合，草案去除 `/api`。请特别测试 `/api`、`/api/`、`/apix` 和带查询参数的请求。GatePine 按完整路径段匹配，Nginx 普通前缀可能覆盖更多字符串。
2. 静态站点支持常见的 `root`、`index.html` 及简单的 `try_files` 首页回退。复核缺失资源的真实 404、HTML 导航、目录首页和缓存行为。
3. 只处理普通路径、固定上游、节点权重与主备、简单 Host 透传。正则、命名或精确位置、变量目标、复杂 URI 替换、鉴权、任意额外指令导致对应站点整体跳过。HTTPS 入口需重新导入证书并绑定域名。
4. 源语义可查 [NGINX location 文档](https://nginx.org/en/docs/http/ngx_http_core_module.html#location) 和 [proxy_pass 文档](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_pass)。此工具只覆盖以上子集，不运行 Nginx 配置检查。

## 三、分析 Higress 控制台 JSON

准备路由与服务源两个数组文件，或保留含 `data` 数组的完整分页结果。先合并所有分页。支持的字段参考 Higress Console [路由模型](https://github.com/higress-group/higress-console/blob/main/frontend/src/interfaces/route.ts)和[服务源模型](https://github.com/higress-group/higress-console/blob/main/frontend/src/interfaces/service-source.ts)，仅核对这一组字段。不同版本和额外插件需要人工比对。

```bash
python3 scripts/migrate.py higress routes.json --sources service-sources.json --port 8080
```

也可以把两个数组放在同一个文件 `bundle.json` 中，执行 `python3 scripts/migrate.py higress bundle.json`。下例创建回环 HTTP 入口，实际回源使用静态节点的端口 8123。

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
      "services": [{"name": "orders.static", "port": 80, "weight": 100}]
    }
  ]
}
```

支持单服务前缀规则与请求方法，来源可为 `static` 或 `dns`。DNS 目标优先使用路由所指定的服务端口，缺失时使用服务源端口。未指定回源协议时暂取 HTTP，需要逐项核实。未提供域名和证书绑定信息的入口只适合本地测试。服务间灰度、注册中心、版本选择、复杂条件及启用的鉴权或其他插件需手工处理。全局与域名级策略必须额外检查。

## 四、复核、试运行与恢复

先记录现有版本和入口。仅将已人工复核的 `config` 内容与目标实例当前配置合并，避免覆盖已有监听器、证书、策略及相同 ID 的资源。走管理端预览和模拟流程，再在隔离端口实测。源配置和静态文件保留至迁移验收完成。

1. 核对域名、监听端口与宿主映射，验证 TLS、Host、错误响应、回源路径和上游身份。
2. 先切换一个低风险域名。若发现异常，恢复原入口或回退到已验证的历史版本。单独恢复证书、文件和宿主映射。
3. 工具本身可通过以下命令运行离线回归。

```bash
python3 -B -m unittest discover -s tests -p test_migrate.py
```
