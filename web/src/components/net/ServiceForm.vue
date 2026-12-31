<script setup lang="ts">
import { computed, nextTick, ref } from 'vue'
import { ArrowDownUp, ChevronDown, Gauge, GitFork, Plus, Route, Server, ShieldCheck, Trash2 } from 'lucide-vue-next'
import type { Config, Service } from '../../types'
import { serviceIssue } from '../ai/targets'
import { address, checkService, httpService, parseIpList } from './resources'

const props = defineProps<{ config: Config, initial?: Service }>()
const emit = defineEmits<{ save:[value:Service], cancel:[] }>()
const value = ref<Service>(props.initial ? JSON.parse(JSON.stringify(props.initial)) : {
  id:'', note:'', llm:false, protocol:'http', endpoints:[{host:'',port:80,weight:1,backup:false}],
  healthPath:'', timeoutMs:0, retries:0, preserveHost:false, serverName:'',
})
const allowInput = ref(value.value.allowIps?.join('\n') ?? '')
const denyInput = ref(value.value.denyIps?.join('\n') ?? '')
value.value.maxInFlight ??= 0
value.value.responseIdleMs ??= 0
const allow = computed(() => parseIpList(allowInput.value))
const deny = computed(() => parseIpList(denyInput.value))
const acl = ref<HTMLDetailsElement>()
const nodes = ref<HTMLElement>()
const submitted = ref(false)
const deployments = computed(() => (props.config.aiTargets ?? []).filter(t => t.serviceId === value.value.id))
const linked = computed(() => {
  const ids = new Set(deployments.value.map(t => t.routeId))
  return props.config.routes.filter(r => (value.value.id && (r.serviceId === value.value.id || r.canaryServiceId === value.value.id)) || ids.has(r.id))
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
const draft = computed(() => {
  const v = value.value
  const result = {
    ...v, note:v.note ?? '', allowIps:allow.value, denyIps:deny.value,
    llm:http.value && !!v.llm, preserveHost:http.value && v.preserveHost,
    serverName:v.protocol === 'https' ? v.serverName : '',
    retries:v.protocol === 'udp' ? 0 : v.retries,
    healthPath:v.protocol === 'udp' ? '' : v.healthPath,
  }
  if (!http.value || !result.maxInFlight) delete result.maxInFlight
  if (!http.value || !result.responseIdleMs) delete result.responseIdleMs
  return result
})
const error = computed(() => {
  if (!submitted.value) return ''
  const issue = checkService(draft.value, props.config, props.initial?.id)
  if (issue) return issue
  for (const target of deployments.value) {
    const reason = serviceIssue(draft.value, target.keyEnv)
    if (reason) return '模型部署 ' + target.id + ' · ' + reason
  }
  return ''
})

// Standbys form a separate rotation, eligible only when no primary is available.
const groups = computed(() => [false,true].map(backup => {
  const entries = value.value.endpoints.flatMap((node, index) => {
    if (!!node.backup !== backup) return []
    const label = node.host ? address(node.host, node.port) : '主机 ' + (index + 1)
    return [{ index, label, weight:Math.max(1, node.weight) }]
  })
  const sum = entries.reduce((n, entry) => n + entry.weight, 0)
  return { backup, entries:entries.map(node => ({...node, share:100*node.weight/sum})) }
}).filter(g => g.entries.length))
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
  nodes.value?.querySelector<HTMLInputElement>('.net-node:last-child input')?.focus()
}
function changeProtocol() {
  const v = value.value
  const first = v.endpoints[0]
  if (v.protocol === 'udp' || v.protocol === 'tcp' || v.healthPath === 'tcp') v.healthPath = ''
  if (!props.initial && first && !first.host && v.endpoints.length === 1 && [80,443].includes(first.port)) {
    first.port = v.protocol === 'https' ? 443 : 80
  }
}
function save() {
  submitted.value = true
  if (acl.value && /^(黑|白)名单/.test(error.value)) acl.value.open = true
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
          <button type="button" class="btn small" :disabled="value.endpoints.length >= 256 || singleNode" @click="add">
            <Plus :size="14"/> 添加节点
          </button>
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
          <button type="button" class="net-icon net-red" :disabled="value.endpoints.length === 1"
            :aria-label="'删除节点 '+(i+1)" @click="value.endpoints.splice(i,1)">
            <Trash2 :size="15"/>
          </button>
        </div>
      </section>
      <div class="limits" :class="{single:value.protocol === 'udp'}">
        <label>超时（毫秒）
          <input v-model.number="value.timeoutMs" type="number" min="0" max="3600000" required>
        </label>
        <label v-if="value.protocol !== 'udp'">重试次数
          <input v-model.number="value.retries" type="number" min="0" max="5" required>
        </label>
        <label v-if="http">健康检查路径
          <input v-model.trim="value.healthPath" placeholder="留空仅被动检查" spellcheck="false">
        </label>
        <label v-else-if="value.protocol === 'tcp'">健康检查
          <select v-model="value.healthPath">
            <option value="">仅被动检查</option>
            <option value="tcp">定期尝试 TCP 建连</option>
          </select>
        </label>
      </div>
      <p class="net-note limits-note">超时填 0 使用默认值 30 秒。<template v-if="http">填写路径后会定期发送 GET 请求。</template></p>
      <label v-if="value.protocol === 'https' && (!deployments.length || value.serverName)">回源 TLS 校验名
        <input v-model.trim="value.serverName" placeholder="origin.example.com" spellcheck="false">
      </label>
      <div v-if="http" class="service-flags">
        <label class="net-check"><input v-model="value.preserveHost" type="checkbox" :disabled="!!deployments.length">转发客户端原始 Host</label>
        <label class="net-check"><input v-model="value.llm" type="checkbox">标记为推理服务</label>
      </div>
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
      <details ref="acl" class="acl" :open="!!(initial?.allowIps?.length || initial?.denyIps?.length)">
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
      <h3><ArrowDownUp :size="16"/>权重分配</h3>
      <section v-for="group in groups" :key="String(group.backup)" class="allocation" :class="{backup:group.backup}">
        <strong>{{ group.backup ? '备用节点' : '主节点' }} · {{ group.entries.length }}</strong>
        <ul>
          <li v-for="node in group.entries" :key="node.index">
            <span :title="node.label">{{ node.label }}</span><b>{{ percent(node.share) }}</b>
            <div aria-hidden="true"><i :style="{width:node.share+'%'}"></i></div>
          </li>
        </ul>
      </section>
      <p class="net-note">组内全可用时的占比，权重 0 按 1 计算。<template v-if="groups.some(g => g.backup)">无可用主节点时启用备用组。</template></p>
      <h3 class="net-subtitle"><Route :size="16"/>关联影响</h3>
      <div v-if="linked.length" class="impact">
        <strong>{{ linked.length }} 条路由</strong>
        <div v-for="r in linked.slice(0,3)" :key="r.id" :title="r.note ? r.id + ' · ' + r.note : r.id">
          {{ r.note || r.id }}<template v-if="r.canaryServiceId === value.id"> · 灰度 {{ r.canaryPercent }}%</template>
        </div>
        <small v-if="linked.length > 3">另有 {{ linked.length - 3 }} 条</small>
      </div>
      <p v-else class="net-note">暂无关联路由。保存后可在路由规则中选择此服务。</p>
      <div v-if="deployments.length" class="impact">
        <strong>{{ deployments.length }} 个模型部署</strong>
        <div v-for="t in deployments.slice(0,3)" :key="t.id" :title="t.id">{{ t.alias }} · {{ t.id }}</div>
        <small v-if="deployments.length > 3">另有 {{ deployments.length - 3 }} 个</small>
        <p class="net-note">仅支持 HTTP 或 HTTPS，不可保留 Host 或改写 TLS 校验名。<template v-if="singleNode">供应商密钥限绑定单个节点。修改地址后请同步核对来源环境变量。</template></p>
      </div>
      <h3 class="net-subtitle"><GitFork :size="16"/>{{ value.protocol.toUpperCase() }} 回源</h3>
      <p class="net-note">{{ protocolHelp[value.protocol] }}</p>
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
.note-label,.net-node-heading,.service-flags,.acl summary{display:flex;align-items:center;gap:8px}
.note-label,.net-node-heading{justify-content:space-between}
.note-label span,.acl summary span{font-size:12px;font-weight:450;color:var(--net-muted)}
.net-nodes{border-block:1px solid var(--subline);padding:14px 0 16px;display:grid;gap:10px}
.net-node-heading h3 span{border-radius:6px;padding:1px 7px;font-size:12px;background:var(--net-tone);color:var(--net-accent)}
.net-node{display:grid;grid-template-columns:minmax(0,1fr) 94px 80px auto auto;align-items:end;gap:10px}
.net-node .net-check,.net-node .net-icon{min-height:38px}
.limits{display:grid;grid-template-columns:1fr 1fr 1.45fr;gap:12px}
.limits.single{grid-template-columns:1fr}
.limits-note{margin-top:-6px;font-size:12px}
.service-flags{flex-wrap:wrap;gap:10px 24px}
.service-flags .net-check{font-weight:500;min-height:22px}
.isolation{display:grid;gap:10px;border-radius:11px;border:1px solid #dfe8f8;background:#f7faff;padding:13px 14px}
.isolation h3 span,.isolation small,.isolation .net-note{color:var(--net-muted);font-weight:400;font-size:12px;line-height:1.55}
.isolation h3 span{margin-left:auto;font-variant-numeric:tabular-nums;color:var(--net-accent)}
.isolation small{display:block;margin-top:6px}
.acl{border:1px solid var(--net-stroke);border-radius:10px;padding:12px 14px}
.acl summary{font-size:13px;font-weight:550;cursor:pointer;list-style:none}
.acl summary::-webkit-details-marker{display:none}
.acl summary svg{color:var(--net-accent)}
.acl summary svg:last-child{transition:transform .18s;color:var(--net-muted)}
.acl summary span{margin-left:auto}
.acl[open] summary{margin-bottom:12px}
.acl[open] summary svg:last-child{transform:rotate(180deg)}
.acl textarea{font:13px/1.55 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;resize:vertical}
.acl p{margin-top:8px;font-size:12px}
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
  .net-node{grid-template-columns:1fr 1fr auto}
  .net-node+.net-node{padding-top:12px;border-top:1px dashed var(--net-stroke)}
  .net-node label:first-child,.limits label:nth-child(3){grid-column:1/-1}
  .net-node label:nth-child(4){grid-column:1/3}
  .limits:not(.single){grid-template-columns:1fr 1fr}
}
@media(max-width:420px){
  .acl summary{flex-wrap:wrap}
  .acl summary span{order:1;margin-left:24px;width:100%}
  .acl summary svg:last-child{margin-left:auto}
}
</style>
