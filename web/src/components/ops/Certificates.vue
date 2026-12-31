<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { FileKey2, Upload, Trash2, RefreshCw, FileCheck2, ShieldCheck, CalendarClock, Link2, CircleAlert, ArrowRight, ArrowUpRight, ChevronRight } from 'lucide-vue-next'
import Pager from './Pager.vue'
import type { Certificate, Context, Listener, Revision } from '../../types'
import Dialog from './Dialog.vue'
import RenewalDialog from './RenewalDialog.vue'
import RenewalStatus from './RenewalStatus.vue'
import { renewalView, type RenewalReport } from './RenewalStatus'
import Search from './Search.vue'
import FilterTabs from './FilterTabs.vue'
import { usePage, dateTime, matches, message, useList } from './shared'

type Info = {
  revision:number; renewal?:RenewalReport
  id: string; subject: string; names: string[]; daysLeft: number; expiresAt: string
  status: 'valid'|'pending'|'expired'|'expiring'|'unavailable'
}
const labels = { valid: '有效', pending: '尚未生效', expired: '已过期', expiring: '即将到期', unavailable: '不可用' }
const { ctx } = defineProps<{ ctx: Context }>()
const { list, loading, failed, refresh } = useList<Info>(ctx, '/certificates')
const renewal = ref(false)
const recordId = ref('')
const readAt = ref(Date.now())
watch(list, () => { readAt.value=Date.now() }, {flush:'sync'})
const mismatch = computed(() => list.value.some(row => row.revision!==ctx.revision))
const query = ref('')
const status = ref('')
const admin = computed(() => ctx.role === 'admin')
// A rotated certificate keeps its logical ID. Compare file versions so a
// different draft never inherits an earlier chain's valid badge.
const activeFiles = ref<Map<string, Certificate>>()
const basisError = ref('')
watch(() => ctx.revision, async revision => {
  activeFiles.value = undefined
  recordId.value = ''
  basisError.value = ''
  try {
    const active = !ctx.dirty ? ctx.config.certificates : !revision ? [] :
      (await ctx.api<Revision>('/revisions/'+revision)).config.certificates
    if (ctx.revision === revision) activeFiles.value = new Map(active.map(c => [c.id, {...c}]))
  } catch (err) {
    if (ctx.revision === revision) basisError.value = message(err)
  }
}, { immediate: true, flush:'post' })
const rows = computed(() => {
  const bindings = new Map<string,Listener[]>()
  const summary = new Map(list.value.map(row => [row.id,row]))
  for (const listener of ctx.config.listeners) {
    for (const id of listener.certificateIds) {
      if (!bindings.has(id)) bindings.set(id,[])
      bindings.get(id)!.push(listener)
    }
  }
  return ctx.config.certificates.map(cert => {
    const active = activeFiles.value?.get(cert.id)
    const pending = !!activeFiles.value && (active?.certFile!==cert.certFile || active?.keyFile!==cert.keyFile)
    const info = !pending && active && !failed.value && !mismatch.value ? summary.get(cert.id) : undefined
    return {
      cert, pending, info, listeners: bindings.get(cert.id) ?? [],
      check: info?.renewal && renewalView(cert.id, info.revision, info.renewal, readAt.value),
    }
  })
})
const record = computed(() => recordId.value ? rows.value.find(row => row.cert.id===recordId.value)?.check : undefined)
const controls = [
  {id:'',label:'全部证书',icon:ShieldCheck,match:()=>true},
  {id:'linked',label:'已关联监听器',icon:Link2,match:(r:typeof rows.value[number])=>!!r.listeners.length},
  {id:'pending',label:'待发布',icon:Upload,match:(r:typeof rows.value[number])=>!!r.pending},
  {id:'attention',label:'需关注',icon:CircleAlert,attention:true,match:(r:typeof rows.value[number])=>!!r.info && (r.info.status!=='valid' || !!r.check?.attention)},
]
const filters = computed(()=>controls.map(c=>({...c,count:rows.value.filter(c.match).length})))
const filtered = computed(() => {
  const condition=controls.find(c=>c.id===status.value)?.match ?? controls[0].match
  return rows.value.filter(row=>condition(row) && matches(query.value,row.cert.id,row.info?.subject ?? '',
    ...row.info?.names ?? [],...row.listeners.map(l=>l.id)))
})
const narrowed = computed(()=>!!query.value || !!status.value)
function clear() {query.value=status.value=''}
const mode = ref<'import'|'rotate'|'remove'|null>(null)
const selected = ref('')
const certPem = ref('')
const keyPem = ref('')
const error = ref('')
const busy = ref(false)
let fileRead = 0
function open(next: typeof mode.value, id = '') {
  fileRead++
  mode.value = next
  selected.value = id
  certPem.value = ''
  keyPem.value = ''
  error.value = ''
}
async function readFile(event: Event, key: boolean) {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  if (!file) return
  input.value = ''
  const sequence = fileRead
  try {
    if (file.size > (key ? 65536 : 1048576)) throw new Error(key ? '私钥不能超过 64 KiB' : '证书不能超过 1 MiB')
    const data = await file.text()
    if (sequence !== fileRead) return
    if (key) keyPem.value = data
    else certPem.value = data
    error.value = ''
  } catch (err) {
    if (sequence === fileRead) error.value = message(err)
  }
}
async function save() {
  const id = selected.value.trim()
  if (!admin.value || busy.value) return
  if (!/^[a-zA-Z0-9_.-]{1,64}$/.test(id) || ['.', '..'].includes(id)) {
    error.value = '请输入有效的标识，支持字母、数字、点、下划线和短横线。'
    return
  }
  error.value = ''
  const existing = ctx.config.certificates.find(c => c.id === id)
  if (mode.value === 'remove') {
    if (ctx.config.listeners.some(l => l.certificateIds.includes(id))) {
      error.value = '请先在监听器中解除此证书的绑定。'
      return
    }
    ctx.config.certificates = ctx.config.certificates.filter(c => c.id !== id)
    open(null)
    ctx.toast('已从草案移除证书引用')
    return
  }
  if (mode.value === 'import' && existing) {
    error.value = '标识已被使用。如需更新证书，请选择替换。'
    return
  }
  if (!certPem.value.includes('-----BEGIN CERTIFICATE-----') || !/-----BEGIN (RSA |EC )?PRIVATE KEY-----/.test(keyPem.value)) {
    error.value = '请提供完整 PEM 证书链与匹配的未加密私钥。'
    return
  }
  busy.value = true
  const revision = ctx.revision
  try {
    const cert = await ctx.api<Certificate>('/certificates/import', 'POST', { id, certPem: certPem.value, keyPem: keyPem.value })
    if (revision !== ctx.revision) throw new Error('导入期间生效版本已改变，请重新确认草案。')
    if (existing) Object.assign(existing, cert)
    else ctx.config.certificates.push(cert)
    clear()
    open(null)
    ctx.toast('证书已校验并写入草案，发布后生效。', 'success')
  } catch (err) {
    error.value = message(err)
  } finally {
    busy.value = false
  }
}
const { page, visible } = usePage(query,status)
</script>
<template>
  <div class="ops-card">
    <FilterTabs v-if="rows.length" v-model="status" label="证书状态" :items="filters"/>
    <Search v-model="query" placeholder="搜索证书、域名或监听器" :loading="loading" @refresh="refresh">
      <button v-if="admin" class="op-btn" @click="renewal = true"><CalendarClock :size="15"/>自动续期</button>
      <button v-if="admin" class="op-btn primary" @click="open('import')"><Upload :size="15"/>导入证书</button>
    </Search>
    <p v-if="failed || basisError" role="alert" class="ops-failure">{{ failed || basisError }}</p>
    <p v-else-if="mismatch" role="alert" class="ops-failure">证书清单和页面基线版本不一致。请先导出草案，核对发布历史并重新加载配置。</p>
    <div v-if="filtered.length" class="ops-scroll op-mobile-list">
      <table>
        <thead><tr><th>证书 / 域名</th><th>有效状态</th><th>到期时间</th><th>关联监听器</th><th v-if="admin">管理</th></tr></thead>
        <tbody>
          <tr v-for="{cert,info,listeners,pending,check} in visible(filtered)" :key="cert.id">
            <td>
              <strong class="op-title"><FileCheck2 :size="15"/>{{ cert.id }}</strong>
              <div v-if="info" class="ops-tip op-wrap" :title="info.subject">{{ info.names?.join('、') || info.subject }}</div>
            </td>
            <td><span v-if="info" class="op-tag" :class="info.status==='valid'?'good':'warn'">{{ labels[info.status] }}</span>
              <span v-else class="op-tag">{{ loading ? '查询中' : pending ? '待发布' : '未获取' }}</span>
              <button v-if="check" type="button" class="report-link" :class="{attention:check.attention}"
                :aria-label="cert.id+' 续期记录，'+check.title" @click="recordId=cert.id">
                <CalendarClock :size="13"/>{{ check.title }}<ChevronRight :size="12"/>
              </button>
            </td>
            <td class="op-mono">{{ dateTime(info?.expiresAt, true) }}
              <div v-if="info?.expiresAt && ['valid','expiring'].includes(info.status)" class="ops-tip">剩余 {{ info.daysLeft }} 天</div>
            </td>
            <td><div class="op-chips"><span class="op-tag" v-for="l in listeners" :key="l.id">{{ l.id }}</span>
              <span v-if="!listeners.length" class="ops-tip">未关联</span></div></td>
            <td v-if="admin"><div class="op-actions">
              <button class="op-btn compact" @click="open('rotate',cert.id)"><RefreshCw :size="13"/>替换</button>
              <button class="op-icon danger" title="移除证书引用" :aria-label="'移除 '+cert.id" @click="open('remove',cert.id)"><Trash2 :size="15"/></button>
            </div></td>
          </tr>
        </tbody>
      </table>
    </div>
    <div v-else-if="!failed" class="ops-empty">
      <FileKey2/><strong>{{ narrowed ? '没有匹配的证书' : loading ? '正在加载证书' : '尚未导入证书' }}</strong>
      <button v-if="narrowed" class="op-btn" @click="clear">清空筛选</button>
      <template v-else-if="!loading">
        <span>{{ admin?'导入 PEM 证书后，可在 HTTPS 监听器中绑定域名。':'管理员导入并发布证书后，可在这里查看域名、有效期和关联监听器。' }}</span>
        <div v-if="admin" class="steps">
          <button @click="open('import')"><b>1</b>导入 PEM</button><ArrowRight :size="14"/>
          <button @click="ctx.navigate('listeners')"><b>2</b>绑定监听器<ArrowUpRight :size="13"/></button><ArrowRight :size="14"/>
          <span><b>3</b>发布并验证</span>
        </div>
      </template>
    </div>
    <Pager v-model="page" :count="filtered.length" />
  </div>
  <p class="ops-tip">关联关系按当前草案展示。证书状态来自已发布版本，替换后请重新发布并验证客户端握手。</p>
  <RenewalStatus v-if="record" :id="recordId" :state="record" :revision="ctx.revision" @close="recordId=''"/>
  <RenewalDialog v-if="admin && renewal" :ctx="ctx" @close="renewal = false" />
  <Dialog v-if="mode === 'remove'" title="移除证书引用" submit="移除引用" danger :error="error" @close="open(null)" @submit="save">
    <p>确认从草案中移除 <strong>{{ selected }}</strong>？服务器中的文件会保留，供历史版本恢复使用。</p>
  </Dialog>
  <Dialog v-else-if="mode" :icon="FileKey2" :title="mode==='rotate' ? '替换证书' : '导入证书'" subtitle="证书与私钥存放在网关主机，草案只记录文件引用。"
    :submit="mode==='rotate' ? '校验并替换' : '校验并导入'" :busy="busy" :error="error" @close="open(null)" @submit="save">
    <label>证书标识<input v-model.trim="selected" required maxlength="64" pattern="[a-zA-Z0-9_.\-]+" :disabled="mode==='rotate' || busy" placeholder="例如 portal-tls"/></label>
    <div v-for="kind in ['cert','key']" :key="kind" class="pem-section">
      <div class="op-actions">
        <label :for="'pem-'+kind">{{ kind==='cert' ? '证书链 PEM' : '私钥 PEM' }}</label>
        <label class="op-btn compact"><Upload :size="13"/>选择文件
          <input type="file" accept=".pem,.key,.crt,.cer,.txt" :disabled="busy" @change="readFile($event,kind==='key')"/>
        </label>
      </div>
      <textarea v-if="kind==='cert'" id="pem-cert" v-model="certPem" required spellcheck="false" rows="4" :disabled="busy" placeholder="-----BEGIN CERTIFICATE-----"/>
      <textarea v-else id="pem-key" v-model="keyPem" required autocomplete="off" spellcheck="false" rows="4" :disabled="busy" placeholder="-----BEGIN PRIVATE KEY-----"/>
      <span class="ops-tip">{{ kind==='cert' ? '服务器证书在前，中间证书在后，最多 1 MiB。' : '提供未加密的匹配私钥，最多 64 KiB。' }}</span>
    </div>
  </Dialog>
</template>
<style scoped>
.report-link {display:flex;align-items:center;gap:4px;padding:3px 0;margin-top:4px;color:var(--blue);font-size:12px;line-height:1.45}
.report-link.attention {color:#92530b}
.report-link:hover {text-decoration:underline;text-underline-offset:3px}
.pem-section .op-actions {justify-content:space-between;margin-bottom:6px}
.pem-section .op-btn {position:relative;overflow:hidden}
.pem-section input[type=file] {position:absolute;inset:0;opacity:0;cursor:pointer}
.pem-section .op-btn:focus-within {outline:2px solid currentColor}
.pem-section textarea {font:12px/1.55 ui-monospace,monospace}
.steps,.steps button,.steps span {display:flex;align-items:center;gap:8px}
.steps {padding:10px;margin-top:10px;border-radius:12px;background:var(--hover);font-size:12px}
.steps button,.steps span {padding:6px 8px;border-radius:7px}
.steps button {color:var(--blue)}
.steps button:hover {background:var(--soft)}
.steps b {display:grid;place-items:center;width:22px;height:22px;background:white;border-radius:50%;box-shadow:var(--shadow)}
.ops-scroll .op-chips .op-tag {max-width:100%;white-space:normal;overflow-wrap:anywhere}
@container ops (max-width:480px) {
  .steps {flex-direction:column;align-items:flex-start;gap:2px;padding:8px 19px}
  .steps>svg {display:none}
}
@container ops (max-width:350px) {
  .ops-tools .op-btn {padding-inline:8px;font-size:12px}
}
@container ops (max-width:760px) {
  .ops-scroll td:nth-child(2) {align-self:start}
  .ops-scroll td:nth-child(3) {grid-column:1/3;color:var(--muted)}
  .ops-scroll td:nth-child(3)::before {content:"到期时间　"}
  .ops-scroll td:nth-child(4) {grid-column:1}
  .ops-scroll td:nth-child(4) .op-chips::before {content:"监听器";font-size:12px;color:var(--muted)}
}
</style>
