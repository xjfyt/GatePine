# 上游地址切换与虚拟主机探活

> **对应代码**
> - `src/pool/dns.rs` — 系统解析、有效期和地址变化通知
> - `src/proxy/client.rs` — 连接池复用、主机名与 TLS 选择
> - `src/proxy/network_tests.rs` — 双地址切换和虚拟主机回环用例
> - `scripts/dns-cutover.py` — 通过容器系统解析器切换上游并核对旧流
> - `scripts/dns-continuity.py` — 并行复核地址集合变化、解析失败和恢复后的连接身份
> - `tests/test_dns_continuity.py` — 核对临时文件、只读挂载与切换顺序
>
> **维护提示** — 调整解析时限、连接复用、探活主机、证书校验或协议适配时复核
> **最后验证** — 2027-01-01，按源码核对连接池与刷新时限。Linux ARM64 和 x86_64 隔离容器复核第五节，其他范围见[工程进度](../../PROGRESS.md)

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

`healthHost` 默认留空，探活会选用 HTTPS 的 `serverName` 和节点端口，未配置时使用节点主机与端口。探活没有入站请求，业务服务的 [`preserveHost` 和 `hostHeader`](../03-config/01-configuration.md) 均不影响探活。指定 `healthHost` 只改变 HTTP 主机，避免对同一 IP 上的默认站点做出错误判断。若虚拟主机要求特定端口，填入完整主机与端口，例如 `status.example.org:8443`。HTTP/1.1 可省略协议的默认端口。

只在 `http`、`https`、`h2c` 服务已开启路径探活时配置该字段。TCP 建连和 UDP 转发不使用 HTTP 主机。探活状态码、恢复次数和调度周期见[流量处理](./01-data-plane.md)。

完整的[同址多站探活演练](../05-maintenance/14-health-switch.md)会在同一版本上交换站点应答，核对连续失败摘除和恢复。

## 二、域名变更时哪些流量会切换

后端容器更换 IP 后，先确认网关所在环境的系统解析器能返回新地址。下述时间从网关上一次成功解析完成起计算。缓存时限由 GatePine 控制，操作系统或上游 DNS 缓存也会影响实际可见时间。

| 条件 | 处理 |
|---|---|
| 节点是 IP | 直接连接，复用池时无需检查域名缓存 |
| 域名缓存未满 30 秒 | 复用当前地址集合，只有新建连接才轮换地址尝试顺序 |
| 缓存满 30 秒 | 下一次 HTTP 请求、主动探活或四层新建会话按需刷新。并发请求共享该主机的刷新，每次刷新最多等 3 秒，另受请求或探测剩余时间限制 |
| 结果新增地址或仅改变顺序 | 已有地址仍有效，保持池中连接。新地址可用于后续建连 |
| 结果删除或替换了地址 | 该域名下原有连接池停止接收新请求。各工作线程在下次选取相应池时按新结果建立连接，即使原上游仍在线 |
| 解析失败或无地址 | 原结果自最后成功起最多保留 120 秒。缓存记录失败后 2 秒内跳过再次刷新。宽限耗尽后即使有可用旧连接也拒绝复用，下一次成功解析后重建传输 |

网关最多缓存 2,048 个主机，每个主机最多 32 个去重地址。缓存淘汰后重新解析。普通 HTTP/1.1、HTTPS、h2c 和 WebSocket 握手遵守同一检查规则。新请求经工作线程最近使用的池快速命中时也会核对地址是否仍可用。DNS 换代只重建原有池键内的传输对象，`upstreamPools.created` 和 `evicted` 仍统计池键注册与容量淘汰。

切换只作用于后续的请求选择。已经开始的 SSE、gRPC、WebSocket、TCP 或 UDP 会话保持原连接，直到正常结束、断开或超时。DNS 更新不会迁移这些会话，也不会自动重放已发送的请求。旧实例下线前应留足排空时间。

### 1、如何估算时间

假设第 0 秒取得地址 A。操作系统缓存、节点摘除和请求间隔都会影响后续切换时间。

1. 持续有流量，第 30 秒刷新时取得 B 且结果不再包含 A。各工作线程在下一次选取连接时使用新集合。
2. 持续有流量，从第 30 秒的第一次刷新起一直失败。前 30 秒已计入 120 秒上限，剩余宽限最多约 90 秒。第 120 秒起，未重新取得地址前不能选用旧池。
3. 第 150 秒才有下一个请求，期间也没有探活。网关可以等到该请求再查。

单次刷新的 3 秒包括等待解析额度和等待系统返回结果。若已有请求在刷新同一主机，排队时间另计。若外层请求先超时或取消，未写入缓存的失败不会启动 2 秒等待。[Rust 的地址解析](https://doc.rust-lang.org/std/net/trait.ToSocketAddrs.html)可能阻塞，[Tokio 1.x 的阻塞任务](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html)启动后不能强行取消。网关让任务持有额度直至退出，每个共享解析器最多 32 个此类任务。

### 2、怎样定位失败

普通 HTTP 服务只有一个节点，且未启用重试或主动探活时，可在[请求诊断](../11-hosts/13-request-diagnosis.md)核对以下结果。它们也可能由其他回源故障引起。先在网关所在网络和运行环境核对系统解析，再看目标实例的请求记录。

| 现象 | 可能的处理路径 |
|---|---|
| 解析失败后仍然返回 200 | 上次成功结果仍在宽限内。若旧地址仍在应答，网关可以继续复用原连接 |
| 502，`upstream_error` | 首次解析失败或已无可用旧地址。地址恢复后，缓存仍可能等到下一次允许刷新时才重试 |
| 504，`upstream_timeout` | 请求或本次尝试的等待时间先耗尽，检查超时配置和系统解析延迟 |
| 503，`no_healthy` | 连续失败可导致被动摘除。即使域名恢复，也需等节点具备再次尝试的条件，见[节点恢复规则](./01-data-plane.md) |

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
python3 -B tests/test_dns_continuity.py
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

## 五、同时复核地址增减和宽限到期

在 Docker 所在宿主机从仓库根目录执行。需要 Python 3.9 以上、本机 Docker Engine、同架构 Linux 版网关和已存在的含 Python 3 及 glibc 的 Linux 镜像。使用不同镜像时通过 `--image` 指定。脚本只使用本地镜像，网络模式为 `none`。容器以非特权用户运行，测试文件和程序只读挂载。

```bash
python3 -B scripts/dns-continuity.py --binary target/release/gatepine --image python:3.12-slim-bookworm
```

脚本在 `work/` 单独生成临时映射文件。在测试容器内按 [glibc 名称服务配置](https://man7.org/linux/man-pages/man5/nsswitch.conf.5.html)使用 `hosts: files`，通过[临时地址表](https://man7.org/linux/man-pages/man5/hosts.5.html)使域名可解析或无记录。宿主机只原地改写该次创建的映射文件。测试使用两台始终在线的 IPv4 回环上游 A、B，两条 HTTP/1.1 客户端连接分别交给两个工作线程。由上游给每条传输连接分配独立标识，避免根据请求次数推断复用。

| 场景 | 成功条件 |
|---|---|
| `multi.test` | 从 A 扩到 A、B，首次刷新后两个工作线程仍复用原来的 A。主动关闭这两条回源连接后，新建连接覆盖 A 和 B。随后删除 A，下次刷新后两个线程均使用新建的 B 连接，原来命中 B 的池也换代 |
| `grace.test` | 从 A 改为无记录，持续请求至接近 120 秒仍复用原连接。宽限到期后两个请求均返回 502，未抵达仍在服务的 A。恢复同一个 A 地址后，两个线程各自重新建连并稳定复用 |
| `cold.test` | 首次无记录，返回 502。临时映射恢复后，短时间内的再次请求仍因失败记录被拒绝，经过 2 秒再请求可到达 B |

约两分钟后成功输出一行 JSON。各时间为相对首批请求的秒数，脚本每约 0.5 秒抽样。下面是复测允许的读数范围，用于发现环境调度过慢或程序行为变化。实际服务的时间从各主机最后一次成功解析完成起算。

| 字段 | 核对内容 |
|---|---|
| `binarySha256`、`arch` | 本次 Linux 二进制的摘要和测试架构 |
| `coldRecoverySeconds` | 测试在失败 2.3 秒后再试，最迟在第 5 秒确认恢复 |
| `multiAddresses`、`firstNewBSeconds` | 扩容后重新拨号分别覆盖 A 和 B，顺序不限。第 34 秒后移除 A，两个线程应在第 60 至 66 秒完成下一轮刷新及换代 |
| `lastGraceSuccessSeconds`、`graceRejectedSeconds` | 第 118 秒起、第 120 秒前取最后一次成功样本。第 122 至 126 秒分别核对两个线程的本地拒绝 |
| `recoveredSeconds`、`stableChecksPerWorker` | 恢复 A 后最迟在第 131 秒观察到两条新连接，随后每线程连续复用 6 次 |
| `oldStreamEvents` | 原 A 的 SSE 事件总数，包含结束标记，按序校验每一条 |

测试同时核对池键的注册数、新建数和淘汰数保持不变。失败时按报错阶段检查测试镜像、时钟与调度负载、映射可见性和连接变化。修正后重新运行即可，原实例无需恢复。此项只验证容器内的系统解析路径，不覆盖上游 DNS 服务器的 TTL、查询超时或公网传播。


### 1、两种架构的测量

两边均用 1 CPU、512 MiB 的断网容器和 2 个工作线程。时间从相应测试阶段的首次请求算起。地址组先加入 B，约 34 秒后才移除 A，不能将表内 60 秒读成每次移除后的等待时间。两次运行在新地址和恢复后的地址上各按工作线程重复核对 6 次。

| 构建 | 双地址拨号顺序 | 两线程首次转新 B，秒 | 宽限内末次成功，秒 | 两线程拒绝过期结果，秒 | 同 A 重连，秒 | 旧流连续事件数 |
|---|---|---|---:|---|---:|---:|
| ARM64 `10e4ef5` | B、A | 60.683 / 60.683 | 118.101 | 122.198 / 122.206 | 124.666 | 249 |
| x86_64 `c3932b6` | B、A | 60.028 / 60.028 | 118.053 | 122.056 / 122.058 | 124.556 | 251 |

两组首次冷解析失败后分别在 2.562 和 2.505 秒观察到恢复。宽限过期后，两线程都返回 502，旧站 A 没有收到新请求。表内时间来自测试端按时点请求，不能当作真实 DNS 刷新或重试的精确毫秒保证。
