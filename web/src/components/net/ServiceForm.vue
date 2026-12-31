<script setup lang="ts">
import { computed, ref } from 'vue'
import { Plus, Trash2 } from 'lucide-vue-next'
import type { Config, Service } from '../../types'
import { checkService } from './resources'

const props = defineProps<{ config: Config, initial?: Service }>()
const emit = defineEmits<{ save:[value:Service], cancel:[] }>()
const value = ref<Service>(props.initial ? JSON.parse(JSON.stringify(props.initial)) : {
  id:'', protocol:'http', endpoints:[{host:'',port:80,weight:1,backup:false}],
  healthPath:'', timeoutMs:0, retries:0, preserveHost:false, serverName:'',
})
const error = ref('')
const linked = computed(() => props.config.routes.filter(r => r.serviceId === props.initial?.id))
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
  const service = {...value.value}
  if (service.protocol !== 'https') service.serverName = ''
  if (service.protocol === 'udp') service.retries = 0
  if (!http.value) {
    service.preserveHost = false
    if (service.protocol !== 'tcp') service.healthPath = ''
  }
  error.value = checkService(service, props.config, props.initial?.id)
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
    <label v-if="http" class="net-check">
      <input v-model="value.preserveHost" type="checkbox">转发客户端原始 Host
    </label>
    <p v-if="linked.length" class="net-note">修改将影响 {{ linked.length }} 条路由，包含 {{ linked.map(r => r.id).join('、') }}。</p>
    <div v-if="error" role="alert" class="net-error">{{ error }}</div>
    <div class="net-foot">
      <button type="button" class="btn" @click="emit('cancel')">取消</button>
      <button type="submit" class="btn primary">保存到草案</button>
    </div>
  </form>
</template>

<style scoped>
.net-nodes{border:1px solid var(--line,#dfe7e3);border-radius:11px;padding:14px;display:grid;gap:12px}
.net-node-heading{display:flex;align-items:center;justify-content:space-between;gap:10px}
.net-node-heading strong{font-size:14px}
.net-node{display:grid;grid-template-columns:2fr 1fr .95fr auto auto;align-items:end;gap:9px}
.net-node .net-check,.net-node .net-icon{min-height:36px}
@media(max-width:640px){
  .net-node{grid-template-columns:1fr 1fr auto;border-top:1px solid var(--line,#dfe7e3);padding-top:10px}
  .net-node label:first-child{grid-column:1/-1}
  .net-node label:nth-child(4){grid-column:1/3}
}
</style>
