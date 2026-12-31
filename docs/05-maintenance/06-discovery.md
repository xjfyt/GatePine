# 从 Docker 标签生成站点与同步节点

> **对应代码**
> - `scripts/discover.py` — 离线转换、本机容器读取、差异与发布保护
> - `scripts/discover_watch.py`、`tests/test_discover_watch.py` — 授权、持续同步、故障恢复与回归
> - `scripts/renew.py` — 共用管理连接与访问密钥文件读取
> - `src/admin.rs`、`src/runtime.rs` — 候选配置预览、发布与版本校验
> - `tests/test_discovery.py` — 标签转换、冲突、故障和发布契约用例
>
> **维护提示** — 调整标签、节点结构、管理权限、端点更新或确认值时核对
> **最后验证** — 2027-01-01，macOS ARM64 上 Python 3.9 和 3.12 各通过 24 项回归，包含临时网关和容器替身。另以 OrbStack 隔离网络验证节点更换、所有副本离线和版本冲突。实际部署的网络可达性与证书须另验

## 一、选择发现范围

前三节用 Python 3 标准库在宿主机执行一次。连续同步需在第五节另外批准并启动。只做离线转换时不需要 Docker、管理密钥或联网。需要实时容器信息时才调用本机 Docker CLI。不要给 GatePine 容器挂载 Docker 套接字。

- 在 GatePine 中先建好 HTTP 或 HTTPS 监听器。只使用打算接入业务的监听，核对监听地址、端口映射、域名解析和 HTTPS 证书。容器与网关必须能通过指定的 Docker 网络互通。
- 只在信任所有部署者的网络上启用。能向该网络添加容器并声明相同标签的人可能改变候选目标。工具不校验应用身份，标签中不得包含认证凭据。
- 容器提供普通 HTTP 上游。只按精确域名创建根路径反向代理。路径分流、访问策略、TLS 回源、静态目录、灰度与四层协议另行设置。初次创建的草案不附带访问限制，发布前务必检查。
- 实时读取只包含所选网络中正在运行且标记为 `gatepine.enable=true` 的容器。Docker 健康状态如有提供，须为 `healthy`。正在启动或异常的实例会阻止所属批次更新。安装依赖和选择依据见[设计记录](../07-inspired/projects/traefik.md)。

示例 Compose 服务使用实际网络名 `pine_apps`。端口填写容器内的 HTTP 端口。没有端口映射也可以通过同网络回源。

```yaml
services:
  blog:
    image: example.invalid/blog:1
    networks: [apps]
    labels:
      gatepine.enable: "true"
      gatepine.host: "blog.example.org"
      gatepine.port: "8080"
      gatepine.group: "blog"
networks:
  apps:
    external: true
    name: pine_apps
```

`gatepine.host` 使用 ASCII 域名，转为小写，不接受通配符或 IP。组名使用 1 至 48 位小写字母、数字、点、短横线或下划线，以字母或数字开头。省略 `gatepine.group` 时用规范化域名，超过组名限制时须显式指定。组名决定服务 ID `docker-blog` 与路由 ID `docker-route-blog`。同组副本必须使用相同的域名和端口，按容器地址生成 1 至 256 个等权节点。优先选择指定网络的 IPv4，缺失时才用全局 IPv6 字段。工具不读取宿主端口，不回退到其他网络。

## 二、离线生成可导入的草案

保存下列示例为 `base.json`。处理现有实例时，换成从该实例导出的**完整**配置或 `GET /admin/v1/config` 的响应。发布时省略的资源会被清空，不能把这里的最小示例直接覆盖到已有实例。

```json
{"listeners":[{"id":"web","protocol":"http","bind":"127.0.0.1","port":8080}],"services":[],"routes":[],"policies":[],"certificates":[]}
```

保存脱敏的 Docker inspect 数组为 `containers.json`。只保留示例里的字段，实际容器若有健康检查，再加上 `State.Health.Status`。完整 inspect 可能包含口令与业务环境变量，请勿复制到仓库或上传。

```json
[
  {
    "State":{"Status":"running"},
    "Config":{"Labels":{"gatepine.enable":"true","gatepine.host":"blog.example.org","gatepine.port":"8080","gatepine.group":"blog"}},
    "NetworkSettings":{"Networks":{"pine_apps":{"IPAddress":"172.30.0.12"}}}
  }
]
```

```bash
python3 scripts/discover.py --config base.json --containers containers.json \
  --network pine_apps --listener web --output draft.json
```

终端按组显示新增、移除的地址以及服务、端口和域名。只有 `--output` 才会保存完整配置，使用新文件，权限限制为仅属主可读写。草案含原配置中的其他业务字段，请妥善保管。把 `draft.json` 导入同一实例的控制台，与当前生效版本逐项核对，在发布前补齐策略、检查目标地址和证书，先试算再发布。离线转换只检查发现所需的字段，不能代替网关预览。

首次创建整批拒绝同名 ID、同监听器上的重叠域名、不同分组共用同一域名及重复节点。已有 `*` 或覆盖当前域名的单标签泛域名也会阻止创建，以免抢占现有流量。使用同名 ID 或备注不能取得已有服务的管理权。

## 三、只替换已有服务的目标

同一批次可重复提供 `--sync 组名=服务ID@域名:端口` 指定多个独立服务。使用 `--sync` 后，其他组不参与，不增删服务和路由。每组至少一个符合条件的实例，任一组为空都不更新。服务须为 HTTP，已在指定的监听器和域名上单独使用。其他站点共享、灰度引用、AI 部署引用或聚合源引用会阻止同步。服务配置非空 `aggregatePaths` 后，即使暂无聚合路由引用也需手工更新节点。此限制同样适用于第五节的持续同步。只支持普通等权 IP 节点，已有主备、摘流、特殊权重或未知节点字段时先人工核对。现有策略、服务备注、限流、探活及其他资源全部保留。

在宿主机用 `--docker` 代替 `--containers` 读取本机容器。默认使用 `/var/run/docker.sock`，可用 `--docker-socket` 指向本机绝对路径。需要对接运行实例时用 `--admin` 代替 `--config`，提供仅属主可读写的普通密钥文件。管理地址只接受回环 HTTP 或验证证书的 HTTPS，可用 `--admin-ca` 指定受信 CA。预览只需 `config:read`，发布还需 `config:write`，建议使用专用短期 [operator 密钥](../10-developer-api/02-access-keys.md)。

```bash
python3 scripts/discover.py --docker --network pine_apps --listener web \
  --admin http://127.0.0.1:9080 --token-file ./operator.key \
  --sync blog=docker-blog@blog.example.org:8080 --allow-subnet 172.30.0.0/24
```

先检查 `baseRevision`、`changes` 与增删节点。只在使用实时 Docker、管理 API、显式服务映射和受限网段且有变化时，预览才会提供 `planId`。重复同一命令并增加 `--apply <planId>` 才会提交，替换尖括号内容为上次返回的值。可重复提供 `--allow-subnet`，原有节点和新节点均须位于指定网段内。全网段不允许。当前实例版本、映射、网络、白名单或目标发生变化时需要重新核对。无变化时不会发布新版本。命令不轮询，不自动下线最后一个节点。

## 四、失败与恢复

| 现象 | 处理方式 |
|---|---|
| 未找到目标、网络切换、Docker 失败、健康状态异常或地址不在白名单 | 不生成部分更新。核对容器、网络名、标签和健康状态，等容器稳定后重新预览。旧地址可能已经失效或被复用，应及时人工处置 |
| 同名、覆盖域名、服务被共用或出现特殊节点 | 核对已有路由和策略。需要复用时在控制台拆分独立服务后再同步 |
| 版本过期、确认值变化、预览警告 | 重新读取线上配置和容器并复核差异，旧计划不可直接重用 |
| 发布响应丢失 | 保留提交前输出的 `operationId`。用原密钥按[操作核对流程](../10-developer-api/01-management-api.md)查询，确认历史和就绪状态，禁止直接重发 |
| 新版本上线后异常 | 检查真实业务请求与回源。确认旧节点仍属于预期应用且可达，再按历史版本回退或发布修正后的地址 |

单次最多 4096 个候选容器，离线容器数组上限 16 MiB，配置文件上限 8 MiB。Docker 读取前后会对比容器列表，仍无法保证网络和健康状态在发布过程中保持不变。用完后删除受控目录中的敏感草案，撤销临时密钥。

可在仓库根目录执行以下离线用例。提供 `GATEPINE_TEST_BINARY` 时另测隔离管理接口。用例不依赖 Docker 守护进程。

```bash
python3 -B -m unittest discover -s tests -p test_discovery.py
```

## 五、可选的持续同步

适用于经常重建容器、希望仅刷新已批准服务的部署。主机需要 Linux 或 macOS、Python 3.9 或更高版本、本地文件系统和 Docker CLI。网关、Compose 和现有的一次性发现命令不会自动启动同步。每份配置只安排一个操作者运行一个前台进程，对应一份完整实例基线。管理密钥本身仍具备实例级读写权限，请保护运行账户及其目录。

### 1、先确认接管范围

1. 先按第三节的一次性命令核对现存服务、网络、域名、端口、节点及允许网段。以控制台和容器来源为准。若存在差异，先手工处理到所有指定组都与当前版本一致。
2. 为这一批同步准备一个新建的、仅当前用户可读写和进入的目录。下例使用 Bash 数组保证后续参数一致，假定密钥文件已准备好。状态目录和密钥应放在仓库之外。
3. 执行预览，只返回当前版本、组数和确认值。检查所有参数和当前线上版本后，用同一组参数批准。批准只写入本机基线，不发布。任一步失败都应先处理提示并重新核对。

```bash
read -r -p '输入仓库外新状态目录的绝对路径 ' watch_dir
read -r -p '输入专用密钥文件的绝对路径 ' watch_key
mkdir -m 700 "$watch_dir"
watch_args=(--network pine_apps --listener web
  --admin http://127.0.0.1:9080 --token-file "$watch_key"
  --sync blog=docker-blog@blog.example.org:8080 --allow-subnet 172.30.0.0/24
  --state-dir "$watch_dir" --interval 30)
python3 scripts/discover_watch.py "${watch_args[@]}" --review
read -r -p '输入已核对的 approvalId ' approval
python3 scripts/discover_watch.py "${watch_args[@]}" --approve "$approval"
```

确认值只匹配对应的线上版本、完整配置、同步范围、路径与轮询间隔。它不能代替管理密钥。切换网关、恢复备份、换 Docker 引擎、改变信任关系或部署账户前，先停止同步，再重新核对归属。相同地址、版本和配置不能证明仍是原实例。

### 2、启动、停止与重新批准

```bash
python3 scripts/discover_watch.py "${watch_args[@]}" --run --rounds 3
```

这条命令**会实际发布满足条件的节点变化**，最多采样三轮。`--rounds` 可取 1 至 10000。省略 `--rounds` 会持续在前台运行，按 Ctrl+C 或发送 SIGTERM 停止。未开始提交时停止不会启动新提交。若正在提交，等待本次响应并核对状态。停止后保留当前配置，没有自动回滚。重启用相同参数再次执行 `--run`。

- 每轮完成后等待 5 至 3600 秒，默认 30 秒。三轮采样包含两次等待。无积压、无并行轮询。连续两轮生成相同变化才预览，预览无异常才提交。待确认的变化只存于内存，重启、短暂异常或恢复原值后重新累计。
- 终端只输出阶段、版本、数量及必要的操作标识或确认值。正常结束为 0，运行失败为 1，命令行解析失败为 2，有限轮数结束时尚有待确认变化为 3。若来源短暂不可用，恢复后仍须连续两轮采样。末轮仍异常时返回 1。
- Docker 读取总时限为 30 秒。管理连接的套接字超时为 15 秒，单次管理响应至多 8 MiB。持续有数据到达时总耗时可能更长。收到停止信号后，进程等待正在读取的结果或超时。管理查询异常、预览失败或结果超限时停止，须核对后手动启动。
- `watch.json` 只保存当前版本、格式信息和摘要，提交前另记录操作标识与候选摘要。运行中每轮检查状态和版本。丢失状态、摘要不符、权限异常或其他人已发布时停止，即便变化仅涉及无关资源。不要手工修改或回填旧状态。
- 发布响应不明时先保留目录和原密钥。重启后按原标识只查询一次，确认操作仍是当前版本且配置完全一致才继续。无法确认时停止，请按第四节检查操作、审计和实际入口，禁止重发。核对结束后若需要重新接管，请在新目录执行第一步。
- 互斥锁只覆盖当前状态目录。应将同一实例的多组映射合并到一个命令，避免并行发布冲突。密钥可在没有待核对操作时于原路径原子替换。停止使用后撤销专用密钥，核实记录后再移除状态。

更多设计约束和验收范围见[指定服务同步设计](../09-archive/specs/2027-01-01-discovery.md)。在仓库根目录运行以下测试。提供 `GATEPINE_TEST_BINARY` 可追加临时网关演练。测试只使用容器替身。

```bash
python3 -B -m unittest discover -s tests -p 'test_discover*.py'
```
