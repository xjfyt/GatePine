<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { ArrowRight, ChevronRight, ExternalLink, LockKeyhole, Settings2 } from 'lucide-vue-next'
import type { AiTarget, Config } from '../../types'
import { aiApiPath, checkId } from '../net/resources'
import { basePaths, capabilityName, capabilityOptions, deploymentIssue, operations, tasks, isLocal, keyName, protocols, providerOrigin, pruneCapabilities, routeOrigin, saveDeployment, serviceIssue } from './targets'
import { presets, serviceFromPreset } from './presets'

const props = defineProps<{config:Config;initial?:AiTarget;routeId?:string;alias?:string;initialTask?:AiTarget['task']}>()
const emit = defineEmits<{save:[config:Config];cancel:[]}>()
const routes = computed(() => props.config.routes.filter(r => r.action === 'ai'))
const services = computed(() => props.config.services.filter(s => !serviceIssue(s,isLocal(s) ? '' : 'GATEPINE_AI_CUSTOM')))
const t = ref<AiTarget>(props.initial ? {task:'',tpm:0,...props.initial} : {
  task:props.initialTask ?? '',tpm:0,
  id:'',routeId:props.routeId || routes.value[0]?.id || '',alias:props.alias || '',
  provider:'openai',serviceId:services.value.length === 1 ? services.value[0].id : '',
  model:'',basePath:'',keyEnv:'',priority:0,weight:1,maxConcurrency:0,rpm:0,
})
const presetId = ref('')
const preset = computed(() => presets.find(p => p.id === presetId.value))
const serviceId = ref('')
const workspace = ref('')
const error = ref('')
const route = computed(() => routes.value.find(r => r.id === t.value.routeId))
const sample = computed(() => {
  const r = route.value
  if (!r) return ''
  const modelsOnly = r.methods?.length && !r.methods.includes('POST')
  return routeOrigin(props.config,r) + aiApiPath(r.pathPrefix,modelsOnly ? 'models' : operations[tasks(t.value)[0]])
})
const aliases = computed(() => [...new Set(props.config.aiTargets?.filter(row => row.routeId === t.value.routeId).map(row => row.alias))])
const matches = computed(() => props.config.aiTargets?.filter(row => row.routeId === t.value.routeId &&
  row.alias === t.value.alias && row.id !== props.initial?.id && tasks(row).some(kind => tasks(t.value).includes(kind))).length ?? 0)
const generated = computed(() => preset.value && serviceFromPreset(preset.value,serviceId.value,workspace.value))
const candidates = computed(() => preset.value ? services.value.filter(s => generated.value &&
  providerOrigin(s) === providerOrigin(generated.value)) : services.value)
const service = computed(() => t.value.serviceId
  ? candidates.value.find(s => s.id === t.value.serviceId) : generated.value)
const origin = computed(() => service.value && providerOrigin(service.value))
const needsKey = computed(() => !!service.value && !isLocal(service.value))
const keepRoute = computed(() => props.initial && props.initial.routeId !== t.value.routeId &&
  !props.config.aiTargets?.some(row => row.routeId === props.initial?.routeId && row.id !== props.initial?.id))
const capabilities = computed(() => capabilityOptions(t.value))
let savedCapabilities:string[] = []
function toggleCapabilities() {
  const target = t.value
  if (target.capabilities != null) {
    savedCapabilities = target.capabilities.slice()
    delete target.capabilities
  } else {
    target.capabilities = pruneCapabilities({...target,capabilities:savedCapabilities})
  }
}
watch([() => t.value.task,() => t.value.provider,() => t.value.capabilities?.includes('stream')],() => {
  if (t.value.capabilities) t.value.capabilities = pruneCapabilities(t.value)
})

function switchProvider() {
  t.value.basePath = ''
  if (t.value.provider !== 'openai') t.value.task = 'chat'
}
function applyPreset() {
  const p = preset.value
  workspace.value = ''
  serviceId.value = p ? 'ai-' + p.id : ''
  error.value = ''
  t.value.provider = p?.provider ?? 'openai'
  if (p && (!t.value.task || p.provider !== 'openai')) t.value.task = 'chat'
  t.value.basePath = p?.basePath ?? ''
  t.value.keyEnv = p ? 'GATEPINE_AI_' + p.id.toUpperCase() : ''
  t.value.serviceId = p ? candidates.value[0]?.id || '' : services.value.length === 1 ? services.value[0].id : ''
}
function save() {
  const create = preset.value && !t.value.serviceId
  const add = create ? generated.value : undefined
  if (create) {
    if (!add) { error.value = '请输入工作空间 ID，仅填写主机名的第一段。'; return }
    const issue = checkId(add.id,props.config.services)
    if (issue) { error.value = '新服务' + issue; return }
    if (props.config.services.length >= 4096) { error.value = '上游服务数量已达上限。'; return }
  }
  if (!service.value) { error.value = '请选择已有服务，或用供应商预设创建新服务。'; return }
  const target = {...t.value,serviceId:service.value.id}
  const config = add ? {...props.config,services:[...props.config.services,add]} : props.config
  error.value = deploymentIssue(target,config,props.initial?.id)
  if (!error.value) emit('save',saveDeployment(props.config,target,add))
}
</script>

<template>
  <form @submit.prevent="save" autocomplete="off">
    <div class="ai-body">
      <div class="pair">
        <label>AI 路由
          <select v-model="t.routeId" aria-label="AI 路由" required>
            <option v-for="r in routes" :key="r.id" :value="r.id">{{ r.id }}{{ r.note ? ' · ' + r.note : '' }}</option>
          </select>
        </label>
        <label>模型别名
          <input v-model.trim="t.alias" aria-label="模型别名" list="ai-aliases" placeholder="chat" maxlength="128" spellcheck="false" required>
          <datalist id="ai-aliases"><option v-for="alias in aliases" :key="alias" :value="alias"/></datalist>
        </label>
      </div>
      <p v-if="route" class="endpoint">
        <code>{{ sample }}</code>
        <span v-if="matches">有 {{ matches }} 个同名部署支持相同任务</span>
        <span v-else>调用方在 model 中填写别名</span>
      </p>
      <small v-if="keepRoute" class="ai-warn">移动后请为原路由补充部署，或在发布前移除空路由。</small>
      <div class="pair">
        <label>部署标识
          <input v-model.trim="t.id" aria-label="部署标识" placeholder="chat-primary" maxlength="64" :readonly="!!initial" spellcheck="false" required>
        </label>
        <label>供应商预设
          <select v-model="presetId" aria-label="供应商预设" @change="applyPreset">
            <option value="">自定义 · 关联已有服务</option>
            <option v-for="p in presets" :key="p.id" :value="p.id">{{ p.name }}</option>
          </select>
        </label>
      </div>
      <label v-if="preset?.workspace">百炼工作空间 ID
        <input v-model.trim="workspace" placeholder="仅填写工作空间 ID" maxlength="63" required @input="t.serviceId=''">
      </label>
      <div class="pair">
        <label>上游服务
          <select v-model="t.serviceId" aria-label="上游服务" :required="!preset" @change="!preset && (t.keyEnv = '')">
            <option value="" :disabled="!preset">{{ preset ? '随部署新建 HTTPS 服务' : '选择已有服务' }}</option>
            <option v-for="s in candidates" :key="s.id" :value="s.id">{{ s.id }}{{ s.note ? ' · ' + s.note : '' }}</option>
          </select>
        </label>
        <label v-if="preset && !t.serviceId">新服务标识
          <input v-model.trim="serviceId" maxlength="64" spellcheck="false" required>
        </label>
        <label v-else>供应商协议
          <select v-model="t.provider" aria-label="供应商协议" :disabled="!!preset" @change="switchProvider">
            <option v-for="(title,id) in protocols" :key="id" :value="id">{{ title }}</option>
          </select>
        </label>
      </div>
      <p v-if="preset" class="pair-hint">
        <span>{{ protocols[preset.provider] }} · {{ origin || preset.host }}</span>
        <a :href="preset.docs" target="_blank" rel="noopener noreferrer">供应商文档 <ExternalLink :size="12"/></a>
      </p>
      <small v-else-if="!services.length">暂无合适的上游。可选择供应商预设，或先在「上游服务」创建单节点 HTTPS 服务或回环 IP 服务。回源 Host 选择目标节点，留空 TLS 校验名。</small>
      <small v-else-if="service">{{ origin || '回环服务 · ' + service.endpoints.length + ' 个节点' }}{{ service.allowIps?.length || service.denyIps?.length ? ' · 已配置 IP 访问控制' : '' }}</small>
      <div class="pair">
        <label>上游模型
          <input v-model.trim="t.model" aria-label="上游模型" :placeholder="preset?.example || '供应商提供的模型 ID'" maxlength="128" spellcheck="false" required>
        </label>
        <label>任务类型
          <select v-model="t.task" aria-label="任务类型">
            <option value="">{{ t.provider==='openai' ? '兼容模式 · 对话和向量' : '兼容模式 · 对话' }}</option>
            <option value="chat">仅对话</option>
            <option v-if="t.provider==='openai'" value="embeddings">仅向量</option>
            <option v-if="t.provider==='openai'" value="responses">Responses · 无状态</option>
          </select>
        </label>
      </div>
      <small v-if="t.task==='responses'">网关会关闭响应存储。请用目标模型和账号验证所选能力。</small>
      <small v-else-if="t.task==='embeddings' || (!t.task && t.provider==='openai')">请确认上游模型支持向量接口。只用于对话时，建议选择「仅对话」。</small>
      <div v-if="capabilities.length || t.capabilities" class="capabilities">
        <label><input type="checkbox" :checked="t.capabilities != null" @change="toggleCapabilities">限定模型能力</label>
        <template v-if="t.capabilities">
          <div v-if="capabilities.length" class="choices" role="group" aria-label="允许的模型能力">
            <label v-for="cap in capabilities" :key="cap">
              <input v-model="t.capabilities" type="checkbox" :value="cap"
                :disabled="cap === 'streamUsage' && !t.capabilities?.includes('stream')">
              {{ capabilityName(t.task,cap) }}
            </label>
          </div>
          <template v-if="t.task==='responses' && t.capabilities.length">
            <p v-if="t.capabilities.includes('tools')" class="function-note">每轮最多一次函数调用。应用收到完整终态后负责校验、授权和执行。</p>
            <p v-if="t.capabilities.some(k => k === 'jsonObject' || k === 'jsonSchema')">一次请求只用一种 JSON 格式。</p>
            <p v-if="!t.capabilities.includes('stream')">当前只接收非流式请求。需要逐段返回时，请同时勾选流式输出。</p>
            <p v-else-if="t.capabilities.length === 1">当前支持普通文本和文本流。</p>
          </template>
          <p v-else>未勾选时仅接收基础非流式请求。切换任务或协议会移除不兼容的能力。</p>
        </template>
        <p v-else-if="t.task==='responses'">默认支持文本和文本流。函数调用和 JSON 格式需启用限定并单独勾选。</p>
        <p v-else>沿用协议默认行为。启用后，只有符合声明的请求才会选中这个部署。</p>
      </div>
      <div class="pair">
        <label>基础路径
          <input v-model.trim="t.basePath" aria-label="基础路径" :placeholder="'默认 ' + basePaths[t.provider]" maxlength="1024" spellcheck="false">
        </label>
        <label>
          <span><LockKeyhole :size="14"/>密钥环境变量{{ needsKey ? '' : ' · 回环 IP 可留空' }}</span>
          <input v-model.trim="t.keyEnv" aria-label="密钥环境变量" placeholder="GATEPINE_AI_PROVIDER" maxlength="128" spellcheck="false" :required="needsKey" autocomplete="off">
        </label>
      </div>
      <div class="env">
        <p>只填写变量名。请在网关进程环境中设置供应商密钥和对应来源。</p>
        <code v-if="origin && keyName(t.keyEnv)">{{ t.keyEnv }}_ORIGIN={{ origin }}</code>
      </div>
      <details>
        <summary><Settings2 :size="15"/>流量分配与限额 <ChevronRight :size="15"/></summary>
        <div class="pair">
          <label>优先级<input v-model.number="t.priority" type="number" min="0" max="1000" required></label>
          <label>权重<input v-model.number="t.weight" type="number" min="0" max="1000" required></label>
          <label>并发上限<input v-model.number="t.maxConcurrency" type="number" min="0" max="1024" required></label>
          <label>每分钟请求上限<input aria-label="每分钟请求上限" v-model.number="t.rpm" type="number" min="0" max="1000000" required></label>
          <label class="wide">每分钟 Token 上限<input v-model.number="t.tpm" aria-label="每分钟 Token 上限" type="number" min="0" max="1000000000" required></label>
        </div>
        <p>同一路由下，别名相同的部署先选较小的优先级，同级按权重分流。权重 0 按 1 计算，并发 0 默认 32，分钟额度 0 表示不限。实际并发还受网关全局上限约束。</p>
        <p>Token 软限按当前 60 秒窗口内的实际用量回报计算。已在途、跨窗口或未回报用量的请求可能导致超额。</p>
      </details>
    </div>
    <footer class="ai-footer">
      <span v-if="error" role="alert">{{ error }}</span>
      <button class="btn" type="button" @click="emit('cancel')">取消</button>
      <button class="btn primary" type="submit">保存到草案 <ArrowRight :size="15"/></button>
    </footer>
  </form>
</template>

<style scoped>
.ai-body,.pair,label,.env { display:grid;gap:15px;min-width:0 }
.pair { grid-template-columns:repeat(2,minmax(0,1fr));gap:12px 16px }
label { gap:6px;font-size:13px;font-weight:550 }
input,select { font-size:13px }
input[readonly] { background:var(--hover);color:var(--muted) }
label span,summary,.pair-hint,.pair-hint a,.endpoint { display:flex;align-items:center;gap:6px }
summary { cursor:pointer;font-size:13px;font-weight:550;min-height:28px }
summary::-webkit-details-marker { display:none }
summary svg:last-child { margin-left:auto }
details[open] summary svg:last-child { transform:rotate(90deg) }
details .pair { margin:12px 0 }
.wide { grid-column:1/-1 }
details p+p { margin-top:6px }
.env { background:#f6f9ff;border:1px solid #e2ebfb;border-radius:10px;padding:12px 14px;gap:6px }
.env code,.endpoint code { color:var(--blue);font-size:12px;overflow-wrap:anywhere }
p,small { color:var(--muted);font-size:12px;line-height:1.65;overflow-wrap:anywhere }
.pair-hint,.endpoint,small { margin-top:-8px;flex-wrap:wrap;justify-content:space-between }
.pair-hint a { text-decoration:none;gap:4px }
.pair-hint a:hover { text-decoration:underline }
.ai-warn { color:#915211 }
.capabilities { display:grid;gap:6px;min-width:0;padding:12px 14px;border:1px solid var(--line);border-radius:10px }
.capabilities label { display:flex;align-items:center;gap:7px;cursor:pointer }
.capabilities input { width:15px;height:15px;margin:0;flex:none }
.choices { display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,126px),1fr));gap:8px;margin:6px 0 }
.function-note { background:var(--soft);color:var(--navy);padding:8px 10px;border-radius:7px }
.choices label { font-weight:450;min-height:28px }
.choices label:has(:disabled) { color:var(--muted);cursor:default }
@media(max-width:560px) { .pair { grid-template-columns:1fr } }
</style>
