# 在本机发布第一个网站

> **对应代码**
> - `src/main.rs` — 数据目录与管理端
> - `web/src/components/net/SiteWizard.vue` — 混合站点向导
> - `scripts/console-smoke.mjs` — 真实控制台回归
>
> **维护提示** — 初始化条件、向导字段或构建流程变化时同步核对
> **最后验证** — 2026-12-31

## 一、编译与首次运行

以下步骤是新实例的本机演练。准备 Git、Node 24、Rust 1.97.1、Python 3、C 编译器和系统开发工具。macOS 可用 Xcode Command Line Tools。静态目录读取面向 Unix。容器内地址与本机不同，Docker 用户请使用[容器部署](../06-build/01-docker.md)。

```sh
npm --prefix web ci
npm run web:build
cargo build --locked --release
mkdir -p data/sites/portal data/demo-api
printf '<h1>GatePine</h1>\n' > data/sites/portal/index.html
printf '{"ok":true}\n' > data/demo-api/health.json
./target/release/gatepine --data-dir ./data --admin 127.0.0.1:9080
```

另开一个终端，在相同目录启动示例后端。

```sh
python3 -m http.server 18080 --bind 127.0.0.1 --directory data/demo-api
```

在浏览器打开 [控制台](http://127.0.0.1:9080/)，使用至少 12 个字符的密码初始化管理员。不要将管理端口暴露到公网。开发时可以用 `npm run web:dev` 启动 Vite，首次初始化应直接通过网关完成。

## 二、创建并试算

进入网站管理，点击“新建站点”，选“混合站点”。用同一条 HTTP 监听同时服务前端和 API。

| 字段 | 值 |
|---|---|
| 域名 | `127.0.0.1` |
| 协议、地址和端口 | HTTP，`127.0.0.1`，`8080` |
| 静态目录 | `portal` |
| API 前缀 | `/api`，启用去前缀 |
| 上游地址 | `http://127.0.0.1:18080` |

保存到草案。路由页可核对站点生成的规则。点“预览发布”，检查所创建的资源和端口。填写发布说明后确认。预检会试绑定端口，但不会检查外部防火墙或远端服务可达性。

## 三、核实真实流量

以下请求应分别返回前端页面、后端 JSON 和 404。最后一项验证静态资源没有被前端回退隐藏。

```sh
curl -fsS http://127.0.0.1:8080/
curl -fsS http://127.0.0.1:8080/api/health.json
curl -sS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/assets/missing.js
```

打开“访问日志”核实路由和状态。修改服务后再发布一次即可从历史版本恢复。退出时分别对示例后端和网关按 Ctrl+C。数据保留在 `data/` 下，重新启动同一目录可继续管理。

## 四、开发环境回归

根目录可选依赖仅供浏览器测试使用。先构建嵌入控制台，设置 CHROMIUM_PATH 指向可用的 Chromium 可执行文件。浏览器验收脚本使用临时目录和随机端口，创建独立测试身份，不操作当前实例。

```sh
npm ci
npm run hooks:install
npm run docs:check:strict
cargo build --locked
node scripts/console-smoke.mjs target/debug/gatepine
```

设置 `GATEPINE_SCREENSHOTS` 可保存各页截图，开发产物放在 `work/` 下。更多协议与数据面验证见[工程验收入口](../08-progress/00-overview.md)。
