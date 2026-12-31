# 上游地址切换与虚拟主机探活

> **对应代码**
> - `src/pool/dns.rs` — 系统解析、有效期和地址变化通知
> - `src/proxy/client.rs` — 连接池复用、主机名与 TLS 选择
> - `src/proxy/network_tests.rs` — 双地址切换和虚拟主机回环用例
> - `scripts/dns-cutover.py` — 通过容器系统解析器切换上游并核对旧流
>
> **维护提示** — 调整解析时限、连接复用、探活主机、证书校验或协议适配时复核
> **最后验证** — 2027-01-01，按源码核对。运行结果与环境限制见[工程进度](../../PROGRESS.md)

## 一、配置同一地址上的多个站点

将节点地址、证书校验名和探活主机分开填写。下面的[服务](../03-config/01-configuration.md)从容器网络内解析 `orders`，用证书上的主机名建立 TLS，向状态站点发送探测。业务请求仍保留进入网关时的主机名。

```json
{
  "id": "orders",
  "protocol": "https",
  "endpoints": [{ "host": "orders", "port": 8443, "weight": 1 }],
  "serverName": "origin.example.org",
  "preserveHost": true,
  "healthPath": "/ready",
  "healthHost": "status.example.org"
}
```

| 用途 | 示例中的实际选择 |
|---|---|
| 业务与探活的连接目标 | 解析 `orders` 后连接选定的 IP 和端口 8443 |
| 业务与探活的 HTTPS 握手 | TLS SNI 与证书校验使用 `origin.example.org`。该证书应由受信任的根签发 |
| 业务 HTTP Host 或 HTTP/2 `:authority` | 由入站请求提供，例如 `shop.example.org` |
| 探活 HTTP Host 或 HTTP/2 `:authority` | `status.example.org`。无需单独解析这个名称 |

`healthHost` 默认留空，探活会选用 HTTPS 的 `serverName` 和节点端口，未配置时使用节点主机与端口。探活没有入站请求，`preserveHost` 不影响探活。指定 `healthHost` 只改变 HTTP 主机，避免对同一 IP 上的默认站点做出错误判断。若虚拟主机要求特定端口，填入完整主机与端口，例如 `status.example.org:8443`。HTTP/1.1 可省略协议的默认端口。

只在 `http`、`https`、`h2c` 服务已开启路径探活时配置该字段。TCP 建连和 UDP 转发不使用 HTTP 主机。探活状态码、恢复次数和调度周期见[流量处理](./01-data-plane.md)。

完整的[同址多站探活演练](../05-maintenance/14-health-switch.md)会在同一版本上交换站点应答，核对连续失败摘除和恢复。

## 二、域名变更时哪些流量会切换

后端容器更换 IP 后，先确认网关所在环境的系统解析器能返回新地址。下述时间从网关上一次成功解析完成起计算。缓存时限由 GatePine 控制，操作系统或上游 DNS 缓存也会影响实际可见时间。

| 条件 | 处理 |
|---|---|
| 节点是 IP | 直接连接，复用池时无需检查域名缓存 |
| 域名缓存未满 30 秒 | 复用当前地址集合，只有新建连接才轮换地址尝试顺序 |
| 缓存满 30 秒 | 下一次 HTTP 请求、主动探活或四层新建会话按需刷新。并发请求共享该主机的刷新，单次系统解析等待上限 3 秒，同时受本次请求或探测剩余时间限制 |
| 结果新增地址或仅改变顺序 | 已有地址仍有效，保持池中连接。新地址可用于后续建连 |
| 结果删除或替换了地址 | 该域名下原有连接池停止接收新请求。各工作线程在下次选取相应池时按新结果建立连接，即使原上游仍在线 |
| 解析失败或无地址 | 原结果自最后成功起最多保留 120 秒，失败后至少间隔 2 秒再尝试解析。宽限耗尽后即使有可用旧连接也拒绝复用，下一次成功解析后重建传输 |

网关最多缓存 2,048 个主机，每个主机最多 32 个去重地址。缓存淘汰后重新解析。普通 HTTP/1.1、HTTPS、h2c 和 WebSocket 握手遵守同一检查规则。新请求经工作线程最近使用的池快速命中时也会核对地址是否仍可用。DNS 换代只重建原有池键内的传输对象，`upstreamPools.created` 和 `evicted` 仍统计池键注册与容量淘汰。

切换只作用于后续的请求选择。已经开始的 SSE、gRPC、WebSocket、TCP 或 UDP 会话保持原连接，直到正常结束、断开或超时。DNS 更新不会迁移这些会话，也不会自动重放已发送的请求。旧实例下线前应留足排空时间。

## 三、如何复核

1. 在隔离环境准备同一域名的 A、B 两个后端，让响应带上不同实例标记。保持 A 在线，持续通过 GatePine 发请求，同时保留一条来自 A 的长流。
2. 将解析结果从 A 改为 B。核对运行网关的容器或主机已能解析到 B。等待下一轮刷新，后续请求应只收到 B 的标记，原长流应能继续读取 A 的输出。
3. 若要切回，先恢复 A 的解析并保持 B 在线。等新请求回到 A 后再逐步停止 B。切换未完成时先排查本机解析缓存、上游超时和节点健康状态。
4. 校验虚拟主机时让同一地址上的两个站点分别返回 200、404，依次修改 `healthHost`，确认探活状态随之变化。HTTPS 同时检查握手使用的名称与证书。探活成功只说明指定站点可用，业务主机需另行验证。

开发验证可从仓库根目录运行以下用例。回环测试向独立解析缓存注入测试地址，避免修改系统 DNS 或真实站点。

```bash
cargo test --locked pool::dns::tests
cargo test --locked proxy::network_tests::dns_
cargo test --locked proxy::network_tests::health_host_
```

## 四、在隔离容器中复核系统解析

从仓库根目录执行。需要本机 Linux Docker Engine、可在测试镜像内运行的同架构 Linux 版 GatePine，以及本地已有的 Python 镜像。示例使用 [Docker 回环网络](https://docs.docker.com/engine/network/drivers/none/)和[只读绑定](https://docs.docker.com/engine/storage/bind-mounts/)。映射文件由本次演练在 `work/` 下单独生成。不要传入宿主机的 hosts 文件或真实服务目录。

```bash
(
  set -eu
  mkdir -p work
  fixture=$(mktemp -d "$PWD/work/gp-dns.XXXXXXXX")
  mkdir "$fixture/signal"
  trap 'rm -f "$fixture/signal/switch-to-b" "$fixture/hosts"
        rmdir "$fixture/signal" "$fixture"' EXIT
  printf '127.0.0.1 origin.test\n127.0.0.1 localhost\n' > "$fixture/hosts"
  (
    for i in $(seq 1 80); do
      test -d "$fixture/signal" || exit 1
      if test -f "$fixture/signal/switch-to-b"; then
        printf '127.0.0.2 origin.test\n127.0.0.1 localhost\n' > "$fixture/hosts"
        exit 0
      fi
      sleep 0.5
    done
    exit 1
  ) &
  watcher=$!
  docker run --rm --pull never --network none --read-only \
    --user "$(id -u):$(id -g)" --cap-drop ALL --security-opt no-new-privileges \
    --tmpfs /tmp:rw,nosuid,nodev,size=64m --memory 512m --cpus 1 \
    --mount "type=bind,src=$fixture/hosts,dst=/etc/hosts,readonly" \
    --mount "type=bind,src=$fixture/signal,dst=/signal" \
    --mount "type=bind,src=$PWD/scripts,dst=/scripts,readonly" \
    --mount "type=bind,src=$PWD/target/release/gatepine,dst=/gatepine,readonly" \
    python:3.12-slim-bookworm \
    python3 -B /scripts/dns-cutover.py --binary /gatepine --switch-dir /signal
  wait "$watcher"
)
```

脚本只写入信号文件和容器内的实例临时目录。它启动 A、B 两个回环 HTTP 上游，打开一条来自 A 的 SSE 和两条持续请求的 HTTP/1.1 连接。两个工作线程都复用 A 的连接后，脚本创建 `switch-to-b` 标记。外部命令此时原地更新临时映射文件。不要通过重命名替换该文件，容器绑定的文件可能仍然指向旧内容。

验收从第一次发出 SSE 请求开始计时。容器系统解析器应在 20 秒内看到 B，两条持续连接应在 35 秒内都切至 B。脚本检查切换前后的各轮请求分别复用对应上游连接，连续 6 次均命中 B，A 仍可直连，旧 SSE 事件连续且收到来自 A 的结束标记，注册池计数未变化。成功时输出一行 JSON，`resolverObservedSeconds` 和 `firstBSeconds` 分别给出系统解析变更与每条连接首次命中 B 的秒数。

若没有看到 B，先复核信号目录写入权限和临时 hosts 文件的挂载。若系统已看到 B 但持续请求仍命中 A，核对实际运行的二进制和缓存刷新逻辑。此演练覆盖容器内系统解析和 HTTP/1.1 连接复用，公网 DNS 的传播时间需在实际环境另测。
