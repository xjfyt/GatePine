<script setup lang="ts">
import { computed, ref } from 'vue'
import { Plus, ShieldCheck, Trash2 } from 'lucide-vue-next'
import type { Config, Service } from '../../types'
import { checkService, parseIpList } from './resources'

const props = defineProps<{ config: Config, initial?: Service }>()
const emit = defineEmits<{ save:[value:Service], cancel:[] }>()
const value = ref<Service>(props.initial ? JSON.parse(JSON.stringify(props.initial)) : {
  id:'', note:'', llm:false, protocol:'http', endpoints:[{host:'',port:80,weight:1,backup:false}],
  healthPath:'', timeoutMs:0, retries:0, preserveHost:false, serverName:'',
})
const allowInput = ref(value.value.allowIps?.join('\n') ?? '')
const denyInput = ref(value.value.denyIps?.join('\n') ?? '')
const allow = computed(() => parseIpList(allowInput.value))
const deny = computed(() => parseIpList(denyInput.value))
const acl = ref<HTMLDetailsElement>()
const error = ref('')
const linked = computed(() => props.config.routes.filter(r => r.serviceId === props.initial?.id))
const protocolHelp: Record<string,string> = {
  http:'HTTP 适用于常规网站、API、WebSocket 和 SSE。gRPC 回源请选择 H2C 或支持 HTTP/2 的 HTTPS。',
  https:'HTTPS 使用 TLS 连接上游。gRPC 需要上游通过 ALPN 协商 HTTP/2。',
  h2c:'H2C 用于明文 HTTP/2 和 gRPC，需确认上游直接支持 HTTP/2。',
  tcp:'TCP 可转发 SSH、数据库和自定义二进制协议。通过 TCP 或 TLS 透传监听器接入。',
  udp:'UDP 根据会话转发数据报。会话空闲超时可在对应的路由中调整。',
}
const http = computed(() => ['http','https','h2c'].includes(value.value.protocol))
function add() {
  const { endpoints, protocol } = value.value
  const port = endpoints.at(-1)?.port || (protocol === 'https' ? 443 : 80)
  endpoints.push({host:'',port,weight:1,backup:false})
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
  const service = {...value.value, note:value.value.note ?? '', allowIps:allow.value, denyIps:deny.value,
    llm:http.value && !!value.value.llm}
  if (service.protocol !== 'https') service.serverName = ''
  if (service.protocol === 'udp') service.retries = 0
  if (!http.value) {
    service.preserveHost = false
    if (service.protocol !== 'tcp') service.healthPath = ''
  }
  error.value = checkService(service, props.config, props.initial?.id)
  if (acl.value && /^(黑|白)名单/.test(error.value)) acl.value.open = true
  if (!error.value) emit('save', service)
}
</script>

<template>
  <form class="net-form" @submit.prevent="save">
    <div class="net-grid">
      <label>服务标识
        <input v-model.trim="value.id" placeholder="orders" required maxlength="64" :readonly="!!initial">
      </label>
      <label>回源协议
        <select v-model="value.protocol" @change="changeProtocol">
          <option v-for="p in ['http','https','h2c','tcp','udp']" :key="p" :value="p">{{ p.toUpperCase() }}</option>
        </select>
      </label>
    </div>
    <p class="net-note protocol-hint">{{ protocolHelp[value.protocol] }}</p>
    <label>
      <span class="note-label">服务备注<span>{{ [...(value.note ?? '')].length }} / 512</span></span>
      <input v-model="value.note" placeholder="例如 华东生产环境 · 订单服务" :aria-invalid="[...(value.note ?? '')].length > 512">
    </label>
    <section class="net-nodes">
      <div class="net-node-heading">
        <strong>上游节点 · {{ value.endpoints.length }}</strong>
        <button type="button" class="btn small" :disabled="value.endpoints.length>=256" @click="add"><Plus :size="14"/> 添加节点</button>
      </div>
      <div v-for="(node,i) in value.endpoints" :key="i" class="net-node">
        <label>主机 {{ i+1 }}
          <input v-model.trim="node.host" placeholder="IP、域名或容器名" required>
        </label>
        <label>端口
          <input v-model.number="node.port" type="number" min="1" max="65535" required>
        </label>
        <label>权重
          <input v-model.number="node.weight" type="number" min="0" max="1000" required>
        </label>
        <label class="net-check"><input v-model="node.backup" type="checkbox">备用</label>
        <button type="button" class="net-icon" :disabled="value.endpoints.length === 1"
          :aria-label="'删除节点 '+(i+1)" @click="value.endpoints.splice(i,1)">
          <Trash2 :size="15"/>
        </button>
      </div>
    </section>
    <div class="net-grid">
      <label>超时毫秒数 · 0 使用默认值
        <input v-model.number="value.timeoutMs" type="number" min="0" max="3600000" required>
      </label>
      <label v-if="value.protocol !== 'udp'">重试次数
        <input v-model.number="value.retries" type="number" min="0" max="5" required>
      </label>
      <label v-if="http">健康检查路径
        <input v-model.trim="value.healthPath" placeholder="/health">
      </label>
      <label v-if="value.protocol === 'tcp'">健康检查
        <select v-model="value.healthPath">
          <option value="">仅被动检查</option>
          <option value="tcp">定期尝试 TCP 建连</option>
        </select>
      </label>
      <label v-if="value.protocol === 'https'">回源 TLS 校验名
        <input v-model.trim="value.serverName" placeholder="origin.example.com">
      </label>
    </div>
    <p class="net-note" v-if="http">健康检查路径留空时仅根据请求结果判断状态。填写路径后会主动发送 GET 请求。</p>
    <div v-if="http" class="net-grid service-flags">
      <label class="net-check"><input v-model="value.preserveHost" type="checkbox">转发客户端原始 Host</label>
      <label class="net-check"><input v-model="value.llm" type="checkbox">标记为推理服务</label>
    </div>
    <p v-if="http && value.llm" class="net-note protocol-hint">为此服务单独统计推理请求和流量。令牌数取自上游实际返回的用量。</p>
    <details ref="acl" class="acl" :open="!!(initial?.allowIps?.length || initial?.denyIps?.length)">
      <summary>
        <ShieldCheck :size="16" aria-hidden="true"/> 服务 IP 访问控制
        <span>白名单 {{ allow.length }} · 黑名单 {{ deny.length }}</span>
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
      <p class="net-note">按网关直接连接方的 IP 判断。前置代理或容器网络可能改变来源地址。{{ !http ? '四层规则仅对新会话生效。' : '不读取转发头提供的地址。' }}</p>
    </details>
    <p v-if="linked.length" class="net-note">修改将影响 {{ linked.length }} 条路由，包含 {{ linked.slice(0,5).map(r => r.note || r.id).join('、') }}{{ linked.length > 5 ? '等' : '' }}。</p>
    <div v-if="error" role="alert" class="net-error">{{ error }}</div>
    <div class="net-foot">
      <button type="button" class="btn" @click="emit('cancel')">取消</button>
      <button type="submit" class="btn primary">保存到草案</button>
    </div>
  </form>
</template>

<style scoped>
.protocol-hint{margin-top:-7px}
.note-label{display:flex;justify-content:space-between}
.note-label span,.acl summary span{font-size:12px;font-weight:450;color:var(--net-muted)}
.service-flags{gap:8px}
.service-flags .net-check{min-height:26px}
.acl{border:1px solid var(--net-stroke);border-radius:10px;padding:12px 14px}
.acl summary{font-size:13px;font-weight:550;color:var(--navy);cursor:pointer}
.acl summary svg{vertical-align:middle;margin:0 4px}
.acl summary span{float:right}
.acl[open] summary{margin-bottom:12px}
.acl textarea{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;line-height:1.55;resize:vertical}
.acl p{margin-top:8px}
@media(max-width:450px){.acl summary span{float:none;display:block;margin:4px 0 0 19px}}

.net-nodes{border:1px solid var(--line,#dfe5ef);border-radius:11px;padding:14px;display:grid;gap:12px}
.net-node-heading{display:flex;align-items:center;justify-content:space-between;gap:10px}
.net-node-heading strong{font-size:14px}
.net-node{display:grid;grid-template-columns:2fr 1fr .95fr auto auto;align-items:end;gap:9px}
.net-node .net-check,.net-node .net-icon{min-height:36px}
@media(max-width:640px){
  .net-node{grid-template-columns:1fr 1fr auto;border-top:1px solid var(--line,#dfe5ef);padding-top:10px}
  .net-node label:first-child{grid-column:1/-1}
  .net-node label:nth-child(4){grid-column:1/3}
}
</style>
