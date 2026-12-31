# 同一地址上的站点探活演练

> **对应代码**
> - `src/pool.rs` — 周期探测、摘除和恢复
> - `src/proxy/client.rs` — 连接目标、探活主机和 TLS 名称
> - `tests/test_health_switch.py` — 回环站点互换、节点状态与业务转发检查
>
> **维护提示** — 变更探测周期、主机选择、证书校验、池键或恢复阈值时核对
> **最后验证** — 2027-01-01

## 一、何时运行

多个服务共享一个地址时，默认站点返回成功并不能说明其他站点可用。这个演练在同一网关、同一配置版本里切换上游的健康响应，核对每个服务能否独立停用和恢复。线上配置方法见[地址与探活](../04-modules/03-dns.md)。

从仓库根目录运行。需要可执行的 GatePine、Python 3.9 或更新版本和 OpenSSL。脚本只使用回环地址、临时端口、一次性账号与临时 CA。测试完成后自动关闭进程并清除目录。

```bash
cargo build --locked --bin gatepine
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" python3 -B tests/test_health_switch.py -v
```

首次运行前确认 OpenSSL 在 `PATH` 内。未提供网关路径或找不到 OpenSSL 时会跳过用例。普通 Python 环境覆盖 HTTP 和 HTTPS 的 HTTP/1.1 回源。若要同时验证 h2c 和 HTTPS 协商 HTTP/2，使用下列命令。它通过 uv 为测试单独安装 [h2 4.3.0](https://pypi.org/project/h2/4.3.0/)，网关运行时无需该依赖。

```bash
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" uv run --script tests/test_health_switch.py -v
```

## 二、观察六轮探测

每种回源协议附着三个服务，共用该组的 IP 和端口。A、B 分别指定不同的 `healthHost`，其中一个带显式端口。对照服务不填该字段。三个服务均保留业务 Host，只有 `/ready` 按探测主机返回 200 或 404。

| 轮次 | A 站点 | B 站点 | 预期能接收新请求的站点 |
|---|---|---|---|
| 1、2 | 200 | 404 | A、B 和对照站点 |
| 3 | 200 | 404 | A 和对照站点 |
| 4 | 404 | 200 | A 和对照站点 |
| 5 | 404 | 200 | A、B 和对照站点 |
| 6 | 404 | 200 | B 和对照站点 |

发布后立即探测，后续间隔 10 秒，整组通常需要约 50 秒。脚本按上游收到的探测次数和[管理指标](../10-developer-api/01-management-api.md)的 `health[]` 进行比对。第 3、6 轮后同时发出业务请求，可用服务返回 200 并保留入站主机，已摘除服务返回 503 且没有请求抵达上游。中间不发业务请求，防止业务成功重置连续失败次数。完整的摘除规则见[流量处理](../04-modules/01-data-plane.md)。

## 三、定位差异

- 对照站点的 HTTP Host 或 HTTP/2 `:authority` 应使用节点地址和端口，HTTPS 使用 `serverName` 和节点端口。显式指定探活主机后，核对名称与端口是否原样送达。
- TLS 握手与证书校验统一使用 `serverName`。测试证书仅覆盖该名称。若 HTTPS 组没有收到探测，先检查临时 CA、证书名称和协议协商。
- 收到正确的探测但健康状态未切换时，核对该服务的连续失败和恢复次数。生产实例还要检查是否有并发业务流量、人工摘流、配置变化或其他节点参与选择。
- 演练覆盖单节点服务的周期探活。多节点主备选择、实际部署环境的 CA、外部 DNS 和跨进程接管需要分别检查。
