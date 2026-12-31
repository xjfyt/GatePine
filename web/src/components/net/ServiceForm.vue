<script setup lang="ts">
import { computed, nextTick, ref, shallowRef } from 'vue'
import { Activity, ArrowDownUp, ChevronDown, Gauge, GitFork, GitMerge, Plus, RefreshCw, Route, Server, ShieldCheck, Trash2 } from 'lucide-vue-next'
import type { Config, Context, GatewayMetrics, Service } from '../../types'
import { serviceIssue } from '../ai/targets'
import { address, checkService, httpService, parseIpList, validAddress } from './resources'
import { aggregateServiceIssue, withAggregatePaths } from './Aggregate'
import { allocation, hostSelection, hostSummary, publishedHealth, serviceDraft, type Sample } from './ServiceLifecycle'

const props = defineProps<{ config: Config, initial?: Service, published?: Config, ctx?: Context }>()
const emit = defineEmits<{ save:[value:Service], cancel:[] }>()
const value = ref<Service>(props.initial ? JSON.parse(JSON.stringify(props.initial)) : {
  id:'', note:'', llm:false, protocol:'http', endpoints:[{host:'',port:80,weight:1,backup:false}],
  healthPath:'', timeoutMs:0, retries:0, preserveHost:false, serverName:'',
})
const allowInput = ref(value.value.allowIps?.join('\n') ?? '')
const denyInput = ref(value.value.denyIps?.join('\n') ?? '')
const pathInput = ref(value.value.aggregatePaths?.join('\n') ?? '')
const host = ref(hostSelection(value.value))
const permissions = ref<HTMLDetailsElement>()
value.value.maxInFlight ??= 0
value.value.responseIdleMs ??= 0
value.value.attemptTimeoutMs ??= 0
const webPath = ref(httpService(value.value) ? value.value.healthPath : '')
const tcpPath = ref(value.value.protocol === 'tcp' ? value.value.healthPath : '')
const allow = computed(() => parseIpList(allowInput.value))
const deny = computed(() => parseIpList(denyInput.value))
const acl = ref<HTMLDetailsElement>()
const nodes = ref<HTMLElement>()
const submitted = ref(false)
const deployments = computed(() => (props.config.aiTargets ?? []).filter(t => t.serviceId === value.value.id))
const linked = computed(() => {
  const ids = new Set(deployments.value.map(t => t.routeId))
  const id = value.value.id
  return props.config.routes.filter(r => ids.has(r.id) || (id && (r.serviceId === id || r.canaryServiceId === id ||
    r.aggregate?.sources.some(s => s.serviceId === id))))
})
const protocolHelp: Record<string,string> = {
  http:'支持网站、API、WebSocket 和 SSE。gRPC 回源请选择 H2C 或支持 HTTP/2 的 HTTPS。',
  https:'通过 TLS 连接上游。gRPC 需要上游支持通过 ALPN 协商 HTTP/2。',
  h2c:'用于明文 HTTP/2 和 gRPC，请确认上游可直接接收 HTTP/2 请求。',
  tcp:'支持 SSH、数据库和自定义二进制协议。可通过 TCP 或 TLS 透传监听器接入。',
  udp:'按会话转发数据报。可在路由中调整会话空闲超时。',
}
const http = computed(() => httpService(value.value))
const noteSize = computed(() => [...(value.value.note ?? '')].length)
const singleNode = computed(() => deployments.value.some(t => t.keyEnv))
const draft = computed(() => withAggregatePaths(serviceDraft({
  ...value.value, note:value.value.note ?? '', allowIps:allow.value, denyIps:deny.value,
}, webPath.value, tcpPath.value, host.value),pathInput.value))
const nodeOnly = computed(() => !!(deployments.value.length || draft.value.aggregatePaths?.length))
const nodeHint = computed(() => (deployments.value.length ? '模型部署' : '聚合读取') + '要求回源 Host 使用目标节点。')
const permissionIssue = computed(() => aggregateServiceIssue(draft.value, props.config.listeners, linked.value, validAddress))
const budget = computed(() => value.value.timeoutMs || 30000)
const error = computed(() => {
  if (!submitted.value) return ''
  if (http.value && nodeOnly.value && host.value.mode !== 'node') return nodeHint.value
  const issue = checkService(draft.value, props.config, props.initial?.id) || permissionIssue.value
  if (issue) return issue
  for (const target of deployments.value) {
    const reason = serviceIssue(draft.value, target.keyEnv)
    if (reason) return '模型部署 ' + target.id + ' · ' + reason
  }
  return ''
})

const groups = computed(() => allocation(value.value.endpoints))
const draining = computed(() => value.value.endpoints.filter(n => n.drain).length)
function nodeName(index:number) {
  const node = value.value.endpoints[index]
  return node.host ? address(node.host, node.port) : '主机 ' + (index + 1)
}
const live = computed(() => props.published?.services.find(s => s.id === props.initial?.id))
const loading = ref(false)
const sample = shallowRef<Sample>()
const message = ref('')
const health = computed(() => publishedHealth(sample.value, props.ctx?.revision, live.value, value.value, address))
async function readNodes() {
  const { ctx } = props
  const service = live.value
  if (!ctx || !service || loading.value) return
  const revision = ctx.revision
  loading.value = true
  sample.value = undefined
  message.value = ''
  try {
    const data = await ctx.api<GatewayMetrics>('/metrics')
    if (data.ready !== true) {
      message.value = '网关尚未就绪，暂时无法核对节点。'
    } else if (data.revision !== revision || ctx.revision !== revision) {
      message.value = '线上版本与草案基线不一致。请保留草案并核对发布记录。'
    } else {
      sample.value = {
        revision, at:new Date().toLocaleTimeString('zh-CN', { hour12:false }),
        health:data.health.filter(row => row.service === service.id),
      }
    }
  } catch {
    message.value = '暂时无法获取节点状态，请稍后重试。'
  } finally {
    loading.value = false
  }
}
function percent(share: number) {
  if (share < 0.1) return '< 0.1%'
  if (share < 100 && share > 99.9) return '> 99.9%'
  return Number(share.toFixed(1)) + '%'
}
async function add() {
  const { endpoints, protocol } = value.value
  const port = endpoints.at(-1)?.port || (protocol === 'https' ? 443 : 80)
  endpoints.push({host:'',port,weight:1,backup:false})
  await nextTick()
  nodes.value?.querySelectorAll<HTMLInputElement>('.net-node > label:first-child input')[endpoints.length - 1]?.focus()
}
function changeProtocol() {
  const v = value.value
  const first = v.endpoints[0]
  if (!props.initial && first && !first.host && v.endpoints.length === 1 && [80,443].includes(first.port)) {
    first.port = v.protocol === 'https' ? 443 : 80
  }
}
function save() {
  submitted.value = true
  if (acl.value && /^(黑|白)名单/.test(error.value)) acl.value.open = true
  if (permissions.value && permissionIssue.value) permissions.value.open = true
  if (!error.value) emit('save', draft.value)
}
</script>

<template>
  <form class="net-form net-compose" @submit.prevent="save">
    <div class="net-main">
      <div class="net-grid">
        <label>服务标识
          <input v-model.trim="value.id" placeholder="orders" required maxlength="64" :readonly="!!initial" spellcheck="false">
        </label>
        <label>回源协议
          <select v-model="value.protocol" @change="changeProtocol">
            <option v-for="p in ['http','https','h2c','tcp','udp']" :key="p" :value="p"
              :disabled="!!deployments.length && !['http','https'].includes(p)">{{ p.toUpperCase() }}</option>
          </select>
        </label>
      </div>
      <label>
        <span class="note-label">服务备注<span>{{ noteSize }} / 512</span></span>
        <input v-model="value.note" placeholder="例如 华东生产环境 · 订单服务" :aria-invalid="noteSize > 512">
      </label>
      <section ref="nodes" class="net-nodes">
        <div class="net-node-heading">
          <h3 class="net-subtitle"><Server :size="16"/>上游节点 <span>{{ value.endpoints.length }}</span></h3>
          <button v-if="ctx && live" type="button" class="read-nodes" :disabled="loading" @click="readNodes">
            <RefreshCw v-if="sample" :size="14" aria-hidden="true"/><Activity v-else :size="14" aria-hidden="true"/>
            {{ loading ? '读取中…' : sample ? '刷新线上状态' : '查看线上状态' }}
          </button>
          <button type="button" class="btn small" :disabled="value.endpoints.length >= 256 || singleNode" @click="add">
            <Plus :size="14"/> 添加节点
          </button>
        </div>
        <div v-if="message || sample" role="status" class="sample-meta">
          <span v-if="message">{{ message }}</span>
          <template v-else-if="sample && sample.revision === ctx?.revision">
            <b>线上 v{{ sample.revision }} · {{ sample.at }}</b>
            {{ health.some(Boolean) ? '仅显示与线上匹配的节点，需手动刷新。' : '没有可核对的线上节点。' }}
          </template>
          <span v-else>版本已变化，请重新查询。</span>
        </div>
        <div v-for="(node,i) in value.endpoints" :key="i" class="net-node">
          <label>主机 {{ i+1 }}
            <input v-model.trim="node.host" placeholder="IP、域名或容器名" spellcheck="false" required>
          </label>
          <label>端口
            <input v-model.number="node.port" type="number" min="1" max="65535" required>
          </label>
          <label>权重
            <input v-model.number="node.weight" type="number" min="0" max="1000" required>
          </label>
          <label class="net-check"><input v-model="node.backup" type="checkbox">备用</label>
          <label class="net-check maintenance" :class="{selected:node.drain}">
            <input v-model="node.drain" type="checkbox" :aria-label="'节点 '+(i+1)+' 维护'" aria-describedby="drain-rule">维护
          </label>
          <button type="button" class="net-icon net-red" :disabled="value.endpoints.length === 1"
            :aria-label="'删除节点 '+(i+1)" @click="value.endpoints.splice(i,1)">
            <Trash2 :size="15"/>
          </button>
          <div v-if="health[i]" class="node-health" :class="{paused:health[i]?.drain,down:!health[i]?.healthy}">
            <span>线上</span>
            <b>{{ health[i]?.drain ? '维护中' : health[i]?.healthy ? '可调度' : '健康检查已摘除' }}</b>
            <span v-if="health[i]?.drain && !health[i]?.healthy">健康检查已摘除</span>
            <span>在途 {{ health[i]?.inFlight }}</span>
            <span v-if="!!node.drain !== health[i]?.drain" class="pending">{{ node.drain ? '待维护' : '待解除维护' }}</span>
          </div>
        </div>
        <p id="drain-rule" class="net-note drain-rule">勾选维护并发布后，节点停止接收新流量，已有请求和会话继续。请确认在途数归零后再停机。</p>
        <p v-if="!groups.length" role="alert" class="drain-alert">全部节点均选中维护。发布后，该服务将无法接收新流量。</p>
      </section>
      <div class="limits" :class="{pair:value.protocol === 'udp'}">
        <label>总超时（毫秒）
          <input v-model.number="value.timeoutMs" type="number" min="0" max="3600000" required aria-describedby="time-rule">
        </label>
        <label>单次超时（毫秒）
          <input v-model.number="value.attemptTimeoutMs" type="number" min="0" :max="budget" required aria-describedby="time-rule">
        </label>
        <label v-if="value.protocol !== 'udp'">重试次数
          <input v-model.number="value.retries" type="number" min="0" max="5" required>
        </label>
      </div>
      <p id="time-rule" class="net-note limits-note">
        总超时填 0 使用 30 秒。单次超时填 0 共用总时限，{{ http ? '计时到收到响应头为止，不限制流式正文。' : '仅限制解析和建连时间。' }}
        <template v-if="(value.attemptTimeoutMs || 0) > budget">单次超时不能超过 {{ budget }} 毫秒。</template>
        <template v-else-if="draft.retries && (!value.attemptTimeoutMs || value.attemptTimeoutMs === budget)">首次用尽总时限后将无法重试。</template>
      </p>
      <template v-if="http">
        <div class="net-grid">
          <label>健康检查路径
            <input v-model.trim="webPath" placeholder="留空仅被动检查" spellcheck="false" aria-describedby="probe-rule">
          </label>
          <label>探活主机
            <input v-model.trim="value.healthHost" placeholder="status.example.org:8443" :disabled="!webPath"
              spellcheck="false" aria-describedby="probe-rule">
          </label>
        </div>
        <p id="probe-rule" class="net-note limits-note">
          <template v-if="webPath">定期发送 GET。探活主机仅用于探测请求的 Host，不改变回源地址或 TLS 校验名。</template>
          <template v-else>填写路径后可指定探活主机。<template v-if="value.healthHost">保存时将移除原探活主机。</template></template>
        </p>
      </template>
      <label v-else-if="value.protocol === 'tcp'">健康检查
        <select v-model="tcpPath">
          <option value="">仅被动检查</option>
          <option value="tcp">定期尝试 TCP 建连</option>
        </select>
      </label>
      <p v-if="!http && value.healthHost" class="net-note limits-note">切换协议并保存后将移除 HTTP 探活主机。</p>
      <label v-if="value.protocol === 'https' && (!deployments.length || value.serverName)">回源 TLS 校验名
        <input v-model.trim="value.serverName" placeholder="origin.example.com" spellcheck="false">
      </label>
      <template v-if="http">
        <div :class="{'net-grid':host.mode === 'fixed' || host.mode === 'preserve'}">
          <label>回源 Host
            <select v-model="host.mode" aria-label="回源 Host" aria-describedby="host-rule" :disabled="nodeOnly && host.mode === 'node'">
              <option value="node">目标节点</option>
              <option value="preserve" :disabled="nodeOnly">客户端 Host</option>
              <option value="requestName" :disabled="nodeOnly">客户端主机名</option>
              <option value="fixed" :disabled="nodeOnly">指定 Host</option>
            </select>
          </label>
          <label v-if="host.mode === 'fixed'">指定 Host
            <input v-model="host.value" placeholder="origin.example.org:8443" spellcheck="false" required
              :disabled="nodeOnly" autocapitalize="off" autocomplete="off" aria-describedby="host-rule"
              :aria-invalid="error.startsWith('指定 Host')">
          </label>
          <label v-else-if="host.mode === 'preserve'" class="net-check">
            <input v-model="host.keepDefaultPort" type="checkbox" :disabled="nodeOnly" aria-describedby="host-rule">
            保留显式默认端口
          </label>
        </div>
        <p id="host-rule" class="net-note limits-note" aria-live="polite">
          <template v-if="nodeOnly">
            {{ nodeHint }}
            <template v-if="host.mode !== 'node'">请手动切换后再保存。</template>
          </template>
          <template v-else-if="host.mode === 'preserve'">
            <template v-if="host.keepDefaultPort">保留大小写、末尾的点和端口原写法。未带端口时不补写。格式无效时返回 400。</template>
            <template v-else>沿用兼容设置，HTTP/1.1 回源可能省略默认端口（HTTP 的 :80、HTTPS 的 :443）。</template>
          </template>
          <template v-else-if="host.mode === 'requestName'">使用客户端主机名，转为小写并去掉端口和末尾的点，保留 IPv6 方括号。</template>
          <template v-else-if="host.mode === 'fixed'">仅填主机和可选端口，例如 [2001:db8::1]:8443。不会修改连接地址、探活主机或 TLS 校验名。</template>
          <template v-else>按选中的上游节点发送 Host。探活主机独立配置。</template>
        </p>
        <label class="net-check service-flag"><input v-model="value.llm" type="checkbox">标记为推理服务</label>
      </template>
      <p v-else-if="host.mode !== 'node'" class="net-note limits-note" role="status">切换协议并保存后将移除自定义回源 Host 设置。</p>
      <section v-if="http" class="isolation">
        <h3 class="net-subtitle"><Gauge :size="16" aria-hidden="true"/>服务保护
          <span>{{ value.maxInFlight || value.responseIdleMs ? '已配置' : '0 表示关闭' }}</span>
        </h3>
        <div class="net-grid">
          <div>
            <label>服务并发上限
              <input v-model.number="value.maxInFlight" type="number" min="0" max="1000000" required aria-describedby="concurrency-rule">
            </label>
            <small id="concurrency-rule">所有路由共享。达到上限时立即返回 503。</small>
          </div>
          <div>
            <label>响应体空闲超时（毫秒）
              <input v-model.number="value.responseIdleMs" type="number" min="0" max="86400000" required aria-describedby="progress-rule">
            </label>
            <small id="progress-rule">等待上游正文超时即中断，流式接口请预留心跳间隔。</small>
          </div>
        </div>
        <p v-if="value.maxInFlight || value.responseIdleMs" class="net-note">填 0 关闭对应限制。WebSocket 升级后仅占用并发名额。</p>
      </section>
      <details v-if="['http','https'].includes(value.protocol) || pathInput || initial?.aggregatePaths?.length"
        ref="permissions" class="accordion permissions" :open="!!initial?.aggregatePaths?.length">
        <summary>
          <GitMerge :size="16" aria-hidden="true"/>聚合读取许可
          <span>{{ draft.aggregatePaths?.length ? draft.aggregatePaths.length + ' / 16 条路径' : '未开放' }}</span>
          <ChevronDown :size="15" aria-hidden="true"/>
        </summary>
        <label>允许聚合读取的路径
          <textarea v-model="pathInput" rows="3" spellcheck="false" autocapitalize="off" aria-label="允许聚合读取的路径"
            placeholder="/v1/catalog&#10;/notice" aria-describedby="permission-guide"></textarea>
        </label>
        <p id="permission-guide" class="net-note">每行一条精确路径，每条最多 256 字节。留空关闭。聚合只执行入口路由的认证，请确认调用方可读取完整响应。</p>
        <p class="net-note">请使用固定单播 IP，避开管理端口及所有 TCP 监听端口。回源 Host 选择目标节点，关闭重试和推理标记。HTTPS 还需填写回源 TLS 校验名。</p>
        <p v-if="permissionIssue && !submitted" class="net-error">{{ permissionIssue }}</p>
      </details>
      <details ref="acl" class="acl accordion" :open="!!(initial?.allowIps?.length || initial?.denyIps?.length)">
        <summary>
          <ShieldCheck :size="16" aria-hidden="true"/> 服务 IP 访问控制
          <span>白名单 {{ allow.length }} · 黑名单 {{ deny.length }}</span>
          <ChevronDown :size="15" aria-hidden="true"/>
        </summary>
        <div class="net-grid">
          <label>白名单
            <textarea v-model="allowInput" rows="3" spellcheck="false" placeholder="10.0.0.0/8&#10;2001:db8::/32"></textarea>
          </label>
          <label>黑名单
            <textarea v-model="denyInput" rows="3" spellcheck="false" placeholder="10.0.0.12&#10;2001:db8::1"></textarea>
          </label>
        </div>
        <p class="net-note">每行填写一个 IP 或 CIDR 网段，也可用逗号分隔。每份名单最多 256 项，黑名单优先。白名单留空时允许其余来源。</p>
        <p class="net-note">{{ http ? '默认取直接连接方的 IP。来自监听器所信任代理的请求，改用解析后的来源 IP。' : '按直接连接方 IP 判断，四层规则仅对新会话生效。' }}</p>
      </details>
    </div>

    <aside class="net-rail">
      <h3><ArrowDownUp :size="16"/>权重分配<span v-if="draining" class="drain-count">草案维护 {{ draining }}</span></h3>
      <section v-for="group in groups" :key="String(group.backup)" class="allocation" :class="{backup:group.backup}">
        <strong>{{ group.backup ? '备用节点' : '主节点' }} · {{ group.entries.length }}</strong>
        <ul>
          <li v-for="node in group.entries" :key="node.index">
            <span :title="nodeName(node.index)">{{ nodeName(node.index) }}</span><b>{{ percent(node.share) }}</b>
            <div aria-hidden="true"><i :style="{width:node.share+'%'}"></i></div>
          </li>
        </ul>
      </section>
      <p v-if="groups.length" class="net-note">按草案预估组内占比，排除维护节点，权重 0 按 1 计算。<template v-if="groups.some(g => g.backup)">无可用主节点时启用备用组。</template></p>
      <p v-else class="net-note">无节点可分配。</p>
      <h3 class="net-subtitle"><Route :size="16"/>关联影响</h3>
      <div v-if="linked.length" class="impact">
        <strong>{{ linked.length }} 条路由</strong>
        <div v-for="r in linked.slice(0,3)" :key="r.id" :title="r.note ? r.id + ' · ' + r.note : r.id">
          {{ r.note || r.id }}<template v-if="r.aggregate"> · JSON 聚合</template><template v-else-if="r.canaryServiceId === value.id"> · 灰度 {{ r.canaryPercent }}%</template>
        </div>
        <small v-if="linked.length > 3">另有 {{ linked.length - 3 }} 条</small>
      </div>
      <p v-else class="net-note">暂无关联路由。保存后可在路由规则中选择此服务。</p>
      <div v-if="deployments.length" class="impact">
        <strong>{{ deployments.length }} 个模型部署</strong>
        <div v-for="t in deployments.slice(0,3)" :key="t.id" :title="t.id">{{ t.alias }} · {{ t.id }}</div>
        <small v-if="deployments.length > 3">另有 {{ deployments.length - 3 }} 个</small>
        <p class="net-note">仅支持 HTTP 或 HTTPS，回源 Host 使用目标节点，留空 TLS 校验名。<template v-if="singleNode">供应商密钥限绑定单个节点。修改地址后请同步核对来源环境变量。</template></p>
      </div>
      <h3 class="net-subtitle"><GitFork :size="16"/>{{ value.protocol.toUpperCase() }} 回源</h3>
      <p class="net-note">{{ protocolHelp[value.protocol] }}</p>
      <p v-if="http" class="net-note">{{ hostSummary(draft) || '回源 Host · 目标节点' }}</p>
      <p v-if="http && value.llm" class="net-note">单独统计推理请求和流量，令牌数取自上游实际返回的用量。</p>
    </aside>
    <div class="net-foot">
      <div v-if="error" role="alert" class="net-error">{{ error }}</div>
      <button type="button" class="btn" @click="emit('cancel')">取消</button>
      <button type="submit" class="btn primary">保存到草案</button>
    </div>
  </form>
</template>

<style scoped>
.note-label,.net-node-heading,.accordion summary{display:flex;align-items:center;gap:8px}
.note-label,.net-node-heading{justify-content:space-between}
.note-label span,.accordion summary span{font-size:12px;font-weight:450;color:var(--net-muted)}
.net-nodes{border-block:1px solid var(--subline);padding:14px 0 16px;display:grid;gap:10px}
.net-node-heading{flex-wrap:wrap}
.net-node-heading h3 span{border-radius:6px;padding:1px 7px;font-size:12px;background:var(--net-tone);color:var(--net-accent)}
.read-nodes{display:inline-flex;align-items:center;gap:5px;margin-left:auto;font-size:12px;font-weight:550;color:var(--net-accent);padding:5px 7px;border-radius:6px}
.read-nodes:hover{background:var(--net-tone)}
.sample-meta,.node-health{display:flex;align-items:center;flex-wrap:wrap;gap:4px 10px;font-size:12px;font-variant-numeric:tabular-nums;color:var(--net-muted)}
.sample-meta{background:#f5f8ff;border-radius:8px;padding:8px 10px}
.sample-meta b{font-weight:570;color:var(--net-accent)}
.net-node{display:grid;grid-template-columns:minmax(0,1fr) 88px 76px auto auto auto;align-items:end;gap:6px 10px}
.net-node .net-check,.net-node .net-icon{min-height:38px}
.node-health{grid-column:1/-1;gap:2px 9px}
.node-health b{font-weight:560;color:#117766}
.node-health b::before{content:"";display:inline-block;border-radius:50%;width:6px;height:6px;vertical-align:2px;margin-right:5px;background:currentColor}
.maintenance.selected,.node-health.paused b{color:#966014}
.node-health.down b{color:var(--danger)}
.node-health .pending,.drain-count{padding:1px 7px;border-radius:5px;font-size:12px;color:var(--net-accent);background:var(--net-tone)}
.drain-count{margin-left:auto;font-weight:550}
.drain-rule{font-size:12px}
.drain-alert{padding:9px 11px;background:#fff6e7;color:#8a5307;border-radius:8px;font-size:13px}
.limits{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:12px}
.limits.pair{grid-template-columns:repeat(2,minmax(0,1fr))}
.limits-note{margin-top:-6px;font-size:12px}
.net-main :is(input,select):disabled{background-color:#f5f7fb;color:var(--net-muted);cursor:not-allowed}
.net-main .service-flag{font-weight:500;min-height:22px}
.isolation{display:grid;gap:10px;border-radius:11px;border:1px solid #dfe8f8;background:#f7faff;padding:13px 14px}
.isolation h3 span,.isolation small,.isolation .net-note{color:var(--net-muted);font-weight:400;font-size:12px;line-height:1.55}
.isolation h3 span{margin-left:auto;font-variant-numeric:tabular-nums;color:var(--net-accent)}
.isolation small{display:block;margin-top:6px}
.accordion{border:1px solid var(--net-stroke);border-radius:10px;padding:12px 14px}
.accordion summary{font-size:13px;font-weight:550;cursor:pointer;list-style:none}
.accordion summary::-webkit-details-marker{display:none}
.accordion summary svg{color:var(--net-accent)}
.accordion summary svg:last-child{transition:transform .18s;color:var(--net-muted)}
.accordion summary span{margin-left:auto}
.accordion[open] summary{margin-bottom:12px}
.accordion[open] summary svg:last-child{transform:rotate(180deg)}
.accordion textarea{font:13px/1.55 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;resize:vertical}
.accordion p{margin-top:8px;font-size:12px}
.net-rail{gap:12px}
.net-rail .net-subtitle{margin-top:6px;padding-top:16px;border-color:#dde6f5}
.allocation{padding:12px 13px;border:1px solid var(--net-stroke);border-radius:11px;background:white;box-shadow:var(--shadow)}
.allocation ul{list-style:none;margin:10px 0 0;padding:0;max-height:200px;overflow:auto;scrollbar-width:thin}
.allocation li{display:grid;grid-template-columns:minmax(0,1fr) auto;align-items:center;gap:6px}
.allocation li+li{margin-top:12px}
.allocation strong,.impact strong{font-size:12px;font-weight:600}
.allocation span,.impact div{color:#435673;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-size:12px}
.allocation span{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace}
.allocation b{font-size:12px;color:var(--net-accent);font-weight:600}
.allocation li div{height:5px;grid-column:1/-1;border-radius:4px;background:#eaf0fa}
.allocation i{display:block;border-radius:inherit;height:100%;background:linear-gradient(90deg,#3575e7,#72abff);transition:width .2s ease}
.backup b{color:#617299}
.backup i{background:#96aacd}
.impact{display:grid;gap:5px}
.impact div{border-left:2px solid #c8d8f3;padding-left:8px}
.impact small{color:var(--net-muted)}
.impact p{margin-top:3px}
.net-foot{align-items:center}
.net-foot .net-error{flex:1 1 220px;padding:6px 10px;margin-right:auto}
@media(max-width:620px){
  .net-node{grid-template-columns:minmax(0,1fr) minmax(0,1fr) auto}
  .net-node+.net-node{padding-top:12px;border-top:1px dashed var(--net-stroke)}
  .net-node label:first-child{grid-column:1/3}
  .net-node .net-icon{grid-column:3;grid-row:1}
  .net-node label:nth-child(3),.net-node label:nth-child(5){grid-column:2/4}
  .limits{grid-template-columns:repeat(2,minmax(0,1fr))}
  .limits label:nth-child(3){grid-column:1/-1}
}
@media(max-width:420px){
  .read-nodes{order:1;flex-basis:100%;justify-content:center;min-height:34px;background:var(--net-tone)}
  .accordion summary{flex-wrap:wrap}
  .accordion summary span{order:1;margin-left:24px;width:100%}
  .accordion summary svg:last-child{margin-left:auto}
}
</style>
