<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, reactive, ref, shallowRef } from 'vue'
import { ArrowDownWideNarrow, Check, ChevronDown, ChevronRight, Copy, Download, ListFilter, Pause, Play, Search, X } from 'lucide-vue-next'
import type { AiDecision, Config, GatewayMetrics, LogEntry } from '../../types'
import RequestDiagnosis from './RequestDiagnosis.vue'
import { decisionFor } from './diagnosis'
import { precise } from './display'
import { branchLabel, failed, filterLogs, grpcLabel, matchingRevision, reasonLabel, version, type LogScope } from './logFilter'
import { label } from './ranking'

const props = defineProps<{ metrics: GatewayMetrics; published: Config; revision:number; initial:LogScope }>()
const defaults = { query:'', status:'all', grpcStatus:'', method:'', service:'', revision:'', route:'', reason:'', withUpstream:false, minimumMs:0 }
const filters = reactive({ ...defaults, ...props.initial, slowestFirst:false })
const hasFilters = computed(() => filters.query || filters.method || filters.status !== 'all' || filters.grpcStatus || filters.minimumMs || filters.service || filters.revision || filters.route || filters.reason || filters.withUpstream)
const frozen = shallowRef<LogEntry[] | null>(null)
const logs = computed(() => frozen.value ?? props.metrics.logs)
const grpcStatuses = computed(() => [...new Set([...logs.value.map(row => row.grpcStatus ?? ''), filters.grpcStatus])]
  .filter(code => code && code !== 'all').sort((a,b) => a.localeCompare(b,'en',{numeric:true})))
const methods = computed(() => [...new Set([...logs.value.map(row => row.method), filters.method].filter(Boolean))].sort())
const services = computed(() => [...new Set([...logs.value.map(row => row.service ?? ''), filters.service].filter(Boolean))].sort())
const reasons = computed(() => [...new Set([...logs.value.map(row => row.reason ?? ''), filters.reason].filter(Boolean))].sort())
const versions = computed(() => [...new Set([...logs.value.map(row => version(row) || '0'), filters.revision].filter(Boolean))].sort((a,b) => Number(b)-Number(a)))
const definitions = computed(() => new Map(props.published.routes.map(row => [row.id,row])))
const serviceNotes = computed(() => new Map(props.published.services.map(row => [row.id,row.note?.trim() ?? ''])))
const notes = computed(() => new Map(props.published.routes.map(row => [row.id, row.note?.trim() ?? ''])))
const rows = computed(() => filterLogs(logs.value, notes.value, filters, serviceNotes.value, props.revision))
const peak = computed(() => Math.max(0, ...rows.value.map(row => row.durationMs)))
const errors = computed(() => rows.value.filter(failed).length)
const timestamp = new Intl.DateTimeFormat('zh-CN', {
  month:'2-digit', day:'2-digit', hour:'2-digit', minute:'2-digit', second:'2-digit',
  fractionalSecondDigits:3, hourCycle:'h23',
})

function note(row:LogEntry) {
  if (!matchingRevision(row,props.revision)) return ''
  return notes.value.get(row.route)
}
function serviceName(row:LogEntry) {
  if (!row.service) return '—'
  const text = matchingRevision(row,props.revision) ? serviceNotes.value.get(row.service) : ''
  return [row.service,text].filter(Boolean).join(' · ')
}
function side(row:LogEntry) {
  const current = props.metrics.revision ?? props.revision
  return branchLabel(row,current === props.revision ? definitions.value.get(row.route) : undefined,current)
}
const selected = shallowRef<{row:LogEntry; side:string; decision?:AiDecision}>()
function inspect(row:LogEntry) {
  // Freeze only the selected row and optional decision. A poll can rotate
  // both windows while the dialog is open, independently of list pausing.
  selected.value = {row,side:side(row),decision:decisionFor(row,props.metrics.ai?.recent)}
}
function similar(scope:LogScope) {
  Object.assign(filters,scope)
  selected.value = undefined
}
const copied = ref('')
const manualCopy = ref('')
const copyField = ref<HTMLInputElement>()
let timer:number | undefined
onBeforeUnmount(() => window.clearTimeout(timer))
async function copy(id:string) {
  copied.value = manualCopy.value = ''
  window.clearTimeout(timer)
  try {
    await navigator.clipboard.writeText(id)
    copied.value = id
    timer = window.setTimeout(() => { copied.value = '' }, 1800)
  } catch {
    // Clipboard writing requires a secure context. A plain HTTP intranet
    // deployment must still offer the full, selectable identifier.
    manualCopy.value = id
    await nextTick()
    copyField.value?.focus()
    copyField.value?.select()
  }
}
function displayTime(time: string) {
  const value = Date.parse(time)
  return Number.isFinite(value) ? timestamp.format(value) : '—'
}
function duration(ms: number) {
  if (ms >= 1000) return precise(ms / 1000) + ' s'
  return ms > 0 && ms < 1 ? precise(ms * 1000) + ' μs' : precise(ms) + ' ms'
}
function download() {
  const blob = new Blob([JSON.stringify(rows.value, null, 2)], { type:'application/json' })
  const link = document.createElement('a')
  link.href = URL.createObjectURL(blob)
  link.download = 'gatepine-access-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json'
  link.click()
  setTimeout(() => URL.revokeObjectURL(link.href), 1000)
}
</script>

<template>
  <section class="panel log-panel" aria-label="访问记录">
    <div class="filters">
      <label class="lookup">
        <Search :size="16" />
        <input v-model="filters.query" type="search" aria-label="搜索访问日志" placeholder="请求 ID、路由、服务或备注">
      </label>
      <label class="by-service">
        <select v-model="filters.service" aria-label="按命中服务筛选" :title="filters.service">
          <option value="">全部服务</option>
          <option v-for="id in services" :key="id" :value="id">{{ id }}</option>
        </select>
        <ChevronDown :size="14" />
      </label>
      <label>
        <select v-model="filters.revision" aria-label="按配置版本筛选">
          <option value="">全部版本</option>
          <option v-for="v in versions" :key="v" :value="v">{{ v === '0' ? '未记录' : 'v' + v }}</option>
        </select>
        <ChevronDown :size="14" />
      </label>
      <label>
        <select v-model="filters.reason" aria-label="按处理原因筛选" :disabled="!reasons.length">
          <option value="">全部原因</option>
          <option v-for="reason in reasons" :key="reason" :value="reason">{{ reasonLabel(reason) }}</option>
        </select>
        <ChevronDown :size="14" />
      </label>
      <label>
        <select v-model="filters.method" aria-label="按请求方法筛选">
          <option value="">全部方法</option>
          <option v-for="item in methods" :key="item" :value="item">{{ item }}</option>
        </select>
        <ChevronDown :size="14" />
      </label>
      <label>
        <select v-model="filters.status" aria-label="按状态码筛选">
          <option value="all">全部状态</option>
          <option value="error">仅错误</option>
          <option v-for="item in [1,2,3,4,5]" :key="item" :value="String(item)">{{ item }}xx</option>
        </select>
        <ChevronDown :size="14" />
      </label>
      <label>
        <select v-model="filters.minimumMs" aria-label="按最小耗时筛选">
          <option :value="0">全部耗时</option>
          <option v-for="ms in [1,10,100,500,1000,5000]" :key="ms" :value="ms">≥ {{ duration(ms) }}</option>
        </select>
        <ChevronDown :size="14" />
      </label>
      <div class="actions">
        <button class="btn" :aria-pressed="!!frozen" @click="frozen = frozen ? null : logs.slice()">
          <Play v-if="frozen" :size="14" /><Pause v-else :size="14" />{{ frozen ? '恢复刷新' : '暂停刷新' }}
        </button>
        <button class="btn" :disabled="!rows.length" title="导出当前列表的原始记录，不含路由备注" @click="download"><Download :size="15" />导出 JSON</button>
      </div>
    </div>
    <div v-if="manualCopy" class="manual">
      <label for="manual-request-id">请手动复制请求 ID</label>
      <input id="manual-request-id" ref="copyField" class="mono" readonly :value="manualCopy" @focus="copyField?.select()">
      <button class="icon-btn" aria-label="关闭手动复制" @click="manualCopy=''"><X :size="14"/></button>
    </div>
    <div v-if="filters.route || filters.withUpstream" class="constraints">
      <button v-if="filters.route" @click="filters.route=''">路由 {{ label(filters.route) }} <X :size="13" /></button>
      <button v-if="filters.withUpstream" @click="filters.withUpstream=false">有上游地址 <X :size="13" /></button>
    </div>
    <div class="caption">
      <span class="readout" :class="{ paused:frozen }">
        <i />{{ frozen ? '已暂停列表刷新' : '最近 100 条访问记录' }}
      </span>
      <span>显示 <b>{{ rows.length }}</b> / {{ logs.length }} 条</span>
      <button v-if="errors" class="error-toggle" :aria-pressed="filters.status === 'error'" @click="filters.status = filters.status === 'error' ? 'all' : 'error'">错误 <b class="danger">{{ errors }}</b></button>
      <select v-if="grpcStatuses.length || filters.grpcStatus" v-model="filters.grpcStatus" aria-label="按 gRPC 状态筛选">
        <option value="">不限 gRPC 状态</option>
        <option value="all">仅 gRPC 调用</option>
        <option v-for="code in grpcStatuses" :key="code" :value="code">gRPC {{ grpcLabel(code) }}</option>
      </select>
      <button v-if="hasFilters" class="link" @click="Object.assign(filters, defaults)"><X :size="13"/>清除筛选</button>
      <button class="order" :aria-pressed="filters.slowestFirst" :title="filters.slowestFirst ? '切换为最新优先' : '切换为耗时最长优先'"
              @click="filters.slowestFirst = !filters.slowestFirst">
        <ArrowDownWideNarrow :size="14" />{{ filters.slowestFirst ? '耗时最长优先' : '最新优先' }}
      </button>
    </div>
    <table v-if="rows.length" aria-label="访问日志">
      <thead><tr>
        <th class="time">本地时间</th><th class="method">方法</th><th>路由</th><th>命中服务</th><th class="revision">版本</th><th class="status">状态与原因</th>
        <th class="elapsed" title="横条长度相对当前列表中的最大耗时">耗时</th><th>上游地址</th>
      </tr></thead>
      <tbody>
        <tr v-for="(row, index) in rows" :key="row.time + '-' + index">
          <td :title="row.time" class="time mono">
            {{ displayTime(row.time) }}
            <button v-if="row.requestId" class="trace" :title="row.requestId" :aria-label="'复制请求 ID '+row.requestId" @click="copy(row.requestId)">
              <template v-if="copied === row.requestId"><Check :size="12"/>已复制</template>
              <template v-else><Copy :size="12"/>ID {{ row.requestId.slice(0,8) }}…</template>
            </button>
          </td>
          <td class="method mono" :title="row.method">{{ row.method }}</td>
          <td class="route" :title="[row.route, note(row)].filter(Boolean).join(' · ')">
            {{ label(row.route) || '—' }}
            <small v-if="note(row)">{{ note(row) }}</small>
          </td>
          <td class="service" :title="serviceName(row)">
            <template v-if="row.service">
              <button class="focus" @click="filters.service=row.service">{{ row.service }}</button>
              <small v-if="side(row)" :class="side(row).endsWith('灰度') ? 'canary' : 'primary'">{{ side(row) }}</small>
            </template>
            <span v-else>—</span>
          </td>
          <td class="revision mono">
            <button v-if="version(row)" class="focus" @click="filters.revision=version(row)">v{{ row.revision }}</button>
            <span v-else>—</span>
          </td>
          <td class="status">
            <button class="badge mono" :class="row.status >= 500 ? 'bad' : failed(row) ? 'warn' : 'ok'"
                    title="查看请求诊断" aria-haspopup="dialog" :aria-label="'诊断 '+row.status+' '+(row.requestId || displayTime(row.time))"
                    @click="inspect(row)">{{ row.status }}<ChevronRight :size="12"/></button>
            <button v-if="row.grpcStatus" class="focus cause rpc" :class="{failure:failed(row)}"
                    :title="'gRPC ' + grpcLabel(row.grpcStatus)" @click="filters.grpcStatus=row.grpcStatus">
              gRPC {{ grpcLabel(row.grpcStatus,true) }}
            </button>
            <button v-if="row.reason" class="focus cause" :title="row.reason" @click="filters.reason=row.reason">{{ reasonLabel(row.reason) }}</button>
          </td>
          <td class="elapsed" :title="row.durationMs + ' ms'">
            <div>
              <span>{{ duration(row.durationMs) }}</span>
              <div class="track" aria-hidden="true">
                <i v-if="row.durationMs" :style="{ width:100 * row.durationMs / peak + '%' }" />
              </div>
            </div>
          </td>
          <td class="upstream mono" :title="row.upstream">{{ !row.upstream || row.upstream === '-' ? '—' : row.upstream }}</td>
        </tr>
      </tbody>
    </table>
    <div v-else class="blank" role="status">
      <ListFilter :size="23" />
      <b>{{ logs.length ? '没有符合筛选条件的记录' : '暂无访问记录' }}</b>
      <span>{{ logs.length ? '请调整搜索词或筛选条件。' : '网关完成请求或转发后，记录会显示在这里。' }}</span>
    </div>
    <RequestDiagnosis v-if="selected" :row="selected.row" :side="selected.side" :decision="selected.decision"
                      :time="displayTime(selected.row.time)" :duration="duration(selected.row.durationMs)"
                      @close="selected=undefined" @scope="similar"/>
  </section>
</template>

<style scoped>
.log-panel { overflow:hidden; container:log / inline-size; font-variant-numeric:tabular-nums }
.filters,.actions,.caption,.readout,.elapsed > div { display:flex; align-items:center; gap:9px }
.filters { padding:18px 20px 0; display:grid; grid-template-columns:minmax(210px,1fr) minmax(111px,.65fr) 102px 132px repeat(3,102px) auto }
.filters label:has(select:focus-visible) svg { color:var(--blue) }
.filters label select:focus,.filters label select:hover { border-color:#89acfa }
.manual { padding:12px 20px 0; display:flex; flex-wrap:wrap; align-items:center; gap:8px; font-size:12px; color:var(--muted) }
.manual input { flex:1; min-width:min(100%,210px); max-width:315px; color:var(--text) }
.trace,.cause { font-size:11.5px; color:var(--muted); font-weight:450; margin-top:2px; gap:4px }
.trace { display:flex; color:var(--blue) }
.trace:hover { text-decoration:underline; text-underline-offset:3px }
.constraints { padding:10px 20px 0; display:flex; flex-wrap:wrap; gap:6px }
.caption select { max-width:100%; width:auto; height:30px; font-size:12px; padding:3px 8px; border-radius:6px }
.status .rpc { color:var(--blue); font-weight:550 }
.status .rpc.failure { color:#ac500d }
.constraints button { font-size:12px; font-weight:550; max-width:100%; overflow-wrap:anywhere; color:var(--blue); border-radius:6px; padding:3px 8px; background:var(--soft) }
.focus { display:block; max-width:100%; overflow:hidden; white-space:nowrap; text-overflow:ellipsis; font-weight:500; text-align:left }
.focus:hover,.error-toggle:hover { color:var(--blue); text-decoration:underline; text-underline-offset:3px }
.revision { color:var(--muted); width:74px }
.canary,.primary { color:var(--blue); font-size:11px; font-weight:550; margin-top:1px }
.canary { color:#7353bf }
.canary::before,.primary::before { content:''; display:inline-block; vertical-align:2px; margin-right:5px; width:5px; height:5px; border-radius:50%; background:currentColor }
.filters label { position:relative; width:100%; min-width:0 }
.filters label svg { position:absolute; right:10px; top:50%; transform:translateY(-50%); color:var(--muted); pointer-events:none }

.filters .lookup svg { left:11px }
.filters input,.filters select { font-size:13px }
.filters input { padding-left:35px }
.filters select { appearance:none; padding-right:29px; text-overflow:ellipsis; cursor:pointer }
.actions { margin-left:auto }
.caption { flex-wrap:wrap; padding:12px 20px 14px; gap:8px 16px; font-size:12px; color:var(--muted) }
.caption b { color:var(--text); font-weight:600 }
.caption .danger { color:var(--danger) }
.readout i { width:6px; height:6px; background:var(--blue); border-radius:50%; box-shadow:0 0 0 3px var(--soft) }
.paused i { background:#cb8524; box-shadow:0 0 0 3px #fff3da }
.caption button { gap:4px; font-weight:500; min-height:24px }
.order { margin-left:auto }
.order[aria-pressed=true],.caption button:hover,.link,.btn[aria-pressed=true] { color:var(--blue) }
table { table-layout:fixed; border-top:1px solid var(--subline) }
td,th { padding:11px 12px; white-space:nowrap; text-overflow:ellipsis; overflow:hidden }
.time { width:184px; padding-left:20px }
.method { width:74px }
.status { width:112px }
.elapsed { width:clamp(110px,13cqw,158px) }
.mono { font-size:12px }
td.time,.upstream,small { color:var(--muted) }
td.method,.route { font-weight:550 }
.status .badge { border-radius:6px; font-weight:600; padding-inline:7px 4px; gap:2px }
.status .badge:hover { box-shadow:inset 0 0 0 1px currentColor }
small { display:block; font-size:11.5px; font-weight:400; overflow:hidden; text-overflow:ellipsis }
.elapsed > div { font-size:12px; justify-content:space-between }
.track { width:43%; height:4px; background:var(--subline); border-radius:4px }
.track i { display:block; height:100%; min-width:2px; border-radius:inherit; background:linear-gradient(90deg,#77acfc,#3473ed) }
.blank { display:grid; justify-items:center; align-content:center; text-align:center; border-top:1px solid var(--subline); min-height:230px; padding:28px; color:var(--muted); font-size:13px; gap:6px }
.blank b { color:var(--text); font-size:14px }
.blank svg { color:var(--blue); margin-bottom:8px }
@container log (width < 1210px) {
  .filters { grid-template-columns:repeat(5,minmax(0,1fr)) }
  .filters .lookup { grid-column:1/3 }
  .filters .actions { grid-column:4 / -1 }
}
@container log (width < 940px) {
  .filters { padding:14px 14px 0 }
  .caption { padding-inline:14px; gap:5px 12px }
  td,th { padding-inline:6px }
  .time { width:168px; padding-left:14px }
  .status { width:102px }
  .method { width:66px }
  .elapsed { width:110px }
}
@container log (width < 820px) {
  .filters { grid-template-columns:repeat(3,minmax(0,1fr)) }
  .filters .lookup { grid-column:1 / -1 }
  .filters .actions { grid-area:auto; grid-column:1/-1; justify-content:flex-end }
  .constraints,.manual { padding-inline:14px }
  table,tbody { display:block }
  thead { display:none }
  tr { display:grid; grid-template-columns:auto minmax(0,1fr) auto; grid-template-areas:'time time status' 'method route route' 'service service revision' 'upstream upstream elapsed'; align-items:center; padding:14px; gap:6px 10px }
  tbody tr td[class] { width:auto; white-space:normal; overflow-wrap:anywhere; padding:0; overflow:visible }
  td.time { grid-area:time }
  td.method { grid-area:method; align-self:start; line-height:20px; max-width:20cqw }
  td.status { grid-area:status; justify-self:end; text-align:right; max-width:35cqw }
  .cause { margin-left:auto }
  .route { grid-area:route }
  .service { grid-area:service; display:flex; align-items:start; min-width:0; gap:6px }
  .service small { flex-shrink:0 }
  .revision { grid-area:revision; place-self:start end }
  .service .focus { white-space:normal; overflow-wrap:anywhere }
  .elapsed { grid-area:elapsed; justify-self:end }
  .upstream { grid-area:upstream }
  .upstream::before { content:'上游 '; font-family:inherit }
  .track { width:40px }
}
@container log (width < 455px) {
  .filters { gap:8px 6px; grid-template-columns:repeat(2,minmax(0,1fr)) }
  .filters select { padding-inline:7px 19px; font-size:12px }
  .filters label:not(.lookup) svg { right:5px }
  .filters .actions { margin-left:0 }
  .actions button { flex:1 }
  .manual label { width:100% }
  .caption .readout { width:100% }
}
@container log (width < 340px) {
  .track { display:none }
  .caption { column-gap:8px }
  .filters select { padding-inline:4px 16px }
  .filters label:not(.lookup) svg { right:3px; width:11px }
}
</style>
