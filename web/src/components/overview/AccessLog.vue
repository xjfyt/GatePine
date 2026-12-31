<script setup lang="ts">
import { computed, inject, nextTick, onBeforeUnmount, onMounted, reactive, ref, shallowRef, watch } from 'vue'
import { ArrowDownWideNarrow, Check, ChevronDown, ChevronRight, Copy, Download, ListFilter, Pause, Play, RefreshCw, Search, X } from 'lucide-vue-next'
import type { AiDecision, Config, GatewayMetrics, LogEntry } from '../../types'
import RequestDiagnosis from './RequestDiagnosis.vue'
import { decisionFor } from './diagnosis'
import { precise } from './display'
import { branchLabel, failed, filterLogs, grpcLabel, hasUpstream, matchingRevision, reasonLabel, version, type LogScope, type MinuteSample } from './logFilter'
import { label } from './ranking'
import { matchesRequest, requestNavigation } from './requestFocus'

const props = defineProps<{ metrics: GatewayMetrics; published: Config; revision:number; initial:LogScope; minute?:MinuteSample }>()
const emit = defineEmits<{ release:[] }>()
const defaults = { query:'', status:'all', grpcStatus:'', method:'', service:'', revision:'', route:'', reason:'', withUpstream:false, upstream:'', minimumMs:0 }
const filters = reactive({ ...defaults, ...props.initial, slowestFirst:false })
const requests = inject(requestNavigation)
const target = shallowRef(requests?.take())
if (target.value && !target.value.requestId) {
  filters.route = target.value.route
  filters.revision = String(target.value.revision)
}
watch([() => filters.route, () => filters.revision], () => {
  if (!target.value?.requestId) target.value = undefined
})
const expanded = ref(false)
const tags = computed(() => ([
  { key:'service', value:filters.service && '服务 ' + filters.service },
  { key:'revision', value:filters.revision && (filters.revision === '0' ? '未记录版本' : 'v' + filters.revision) },
  { key:'reason', value:reasonLabel(filters.reason) },
  { key:'method', value:filters.method },
  { key:'status', value:filters.status !== 'all' && filters.status !== 'error' && filters.status + 'xx' },
  { key:'minimumMs', value:filters.minimumMs && '≥ ' + duration(filters.minimumMs) },
  { key:'grpcStatus', value:filters.grpcStatus && (filters.grpcStatus === 'all' ? '仅 gRPC 调用' : 'gRPC ' + grpcLabel(filters.grpcStatus)) },
] as const).filter(tag => tag.value))
const filterCount = computed(() => tags.value.length + Number(!!filters.route) + Number(filters.withUpstream) + Number(!!filters.upstream))
const hasFilters = computed(() => props.minute || target.value || filters.query || filters.status === 'error' || filterCount.value)
function dismiss(key:keyof typeof defaults) {
  Object.assign(filters, { [key]:defaults[key] })
}
function toggleErrors() { filters.status = filters.status === 'error' ? 'all' : 'error' }
const paused = shallowRef<LogEntry[] | null>(null)
const frozen = computed(() => props.minute?.rows ?? paused.value)
const logs = computed(() => frozen.value ?? props.metrics.logs)
const capture = ref<HTMLElement>()
const localMinute = new Intl.DateTimeFormat('zh-CN', {
  month:'2-digit', day:'2-digit', hour:'2-digit', minute:'2-digit', hourCycle:'h23', timeZoneName:'shortOffset',
})
function release() {
  if (!props.minute) return
  clearTarget()
  copied.value = ''
  emit('release')
}
function togglePause() {
  if (props.minute) release()
  else paused.value = paused.value ? null : logs.value.slice()
}
const matches = computed(() => target.value?.requestId ? matchesRequest(logs.value,target.value) : logs.value)
const grpcStatuses = computed(() => [...new Set([...logs.value.map(row => row.grpcStatus ?? ''), filters.grpcStatus])]
  .filter(code => code && code !== 'all').sort((a,b) => a.localeCompare(b,'en',{numeric:true})))
const methods = computed(() => [...new Set([...logs.value.map(row => row.method), filters.method].filter(Boolean))].sort())
const services = computed(() => [...new Set([...logs.value.map(row => row.service ?? ''), filters.service].filter(Boolean))].sort())
const reasons = computed(() => [...new Set([...logs.value.map(row => row.reason ?? ''), filters.reason].filter(Boolean))].sort())
const versions = computed(() => [...new Set([...logs.value.map(row => version(row) || '0'), filters.revision].filter(Boolean))].sort((a,b) => Number(b)-Number(a)))
const definitions = computed(() => new Map(props.published.routes.map(row => [row.id,row])))
const serviceNotes = computed(() => new Map(props.published.services.map(row => [row.id,row.note?.trim() ?? ''])))
const notes = computed(() => new Map(props.published.routes.map(row => [row.id, row.note?.trim() ?? ''])))
const rows = computed(() => filterLogs(matches.value, notes.value, filters, serviceNotes.value, props.revision))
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
function serviceNote(row:LogEntry) {
  return row.service && matchingRevision(row,props.revision) ? serviceNotes.value.get(row.service) : ''
}
function side(row:LogEntry) {
  const current = props.metrics.revision ?? props.revision
  return branchLabel(row,current === props.revision ? definitions.value.get(row.route) : undefined,current)
}
const selected = shallowRef<{row:LogEntry; side:string; decision?:AiDecision; routeNote?:string; serviceNote?:string}>()
function inspect(row:LogEntry) {
  // Preserve the notes of the matching revision alongside the selection.
  selected.value = {row,side:side(row),decision:decisionFor(row,props.metrics.ai?.recent),
    routeNote:note(row),serviceNote:serviceNote(row)}
}
const locating = ref(false)
async function locate() {
  const wanted = target.value
  if (!wanted || locating.value || frozen.value) return
  if (!wanted.requestId || !matches.value.length) {
    locating.value = true
    try {
      await requests?.refresh()
      await nextTick()
    } finally { locating.value = false }
  }
  // Open only on entry or an explicit retry. A later routine poll must not
  // interrupt the user or replace a different selection.
  if (wanted === target.value && wanted.requestId && !frozen.value && !selected.value && matches.value.length === 1)
    inspect(matches.value[0])
}
onMounted(() => {
  if (props.minute) capture.value?.focus({preventScroll:true})
  else void locate()
})
function clearTarget() {
  target.value = undefined
  manualCopy.value = ''
}
function clearFilters() {
  clearTarget()
  release()
  Object.assign(filters, defaults)
}
function similar(scope:LogScope) {
  clearTarget()
  Object.assign(filters,scope)
  selected.value = undefined
}
const copied = ref('')
const manualCopy = ref('')
const copyField = ref<HTMLInputElement>()
let timer:number | undefined
onBeforeUnmount(() => { window.clearTimeout(timer); clearTarget() })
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
  <section class="panel log-panel" :class="{expanded}" aria-label="访问记录">
    <section v-if="minute" ref="capture" class="snapshot" tabindex="-1" aria-label="分钟快照">
      <div>
        <strong>分钟快照</strong>
        <time :datetime="new Date(minute.start).toISOString()">{{ localMinute.format(minute.start) }}</time>
        <span v-if="minute.current">截至本次采样</span>
      </div>
      <div>
        <b>留存错误 {{ minute.retained }} / {{ minute.errors }}</b>
        <button type="button" aria-label="移除分钟筛选" @click="release">移除分钟筛选<X :size="13" aria-hidden="true"/></button>
      </div>
    </section>
    <section v-if="target?.requestId" class="request" aria-label="请求定位">
      <div>
        <b>v{{ target.revision }} · {{ target.route }}</b>
        <button class="icon-btn" aria-label="解除请求定位" @click="clearTarget"><X :size="15"/></button>
      </div>
      <code>{{ target.requestId }}</code>
      <p role="status">
        <template v-if="locating">正在查找最近的访问记录…</template>
        <template v-else-if="!matches.length">暂未找到这条记录。请求可能仍在进行，或已移出最近 100 条。{{ frozen ? '请先恢复刷新。' : '' }}</template>
        <template v-else-if="matches.length > 1">有多个匹配样本，请核对时间后点击对应状态码。</template>
        <template v-else>请求 ID、版本和路由均匹配。</template>
      </p>
      <div class="request-actions">
        <button @click="copy(target.requestId)">
          <Check v-if="copied===target.requestId" :size="14"/><Copy v-else :size="14"/>
          {{ copied===target.requestId ? '已复制' : '复制请求 ID' }}
        </button>
        <button v-if="matches.length < 2" :disabled="locating || !!frozen" @click="locate">
          <RefreshCw v-if="!matches.length" :size="14"/>{{ matches.length ? '诊断请求' : '重试定位' }}
        </button>
      </div>
    </section>
    <p v-else-if="target" class="no-id">未记录请求 ID，已按版本和路由筛选。请核对时间及状态。</p>
    <div class="filters">
      <label class="lookup">
        <Search :size="16" />
        <input v-model="filters.query" type="search" aria-label="搜索访问日志" placeholder="请求 ID、路由、服务或备注">
      </label>
      <div class="compact-controls">
        <button class="btn" :aria-pressed="filters.status === 'error'" @click="toggleErrors">仅错误</button>
        <button class="btn" :aria-expanded="expanded" @click="expanded=!expanded">
          <ListFilter :size="14"/>更多筛选 <b v-if="filterCount">{{ filterCount }}</b>
        </button>
      </div>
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
        <button class="btn" :aria-pressed="!!frozen" @click="togglePause">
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
    <div v-if="filterCount" class="constraints" :class="{'tags-only':!filters.route && !filters.withUpstream && !filters.upstream}">
      <button v-if="filters.route" @click="filters.route=''">路由 {{ label(filters.route) }} <X :size="13" /></button>
      <button v-if="filters.withUpstream" @click="filters.withUpstream=false">有上游地址 <X :size="13" /></button>
      <button v-if="filters.upstream" :aria-label="'移除上游地址 '+filters.upstream" @click="filters.upstream=''">
        <span>上游 {{ filters.upstream }}</span><X :size="13" aria-hidden="true"/>
      </button>
      <button v-for="tag in tags" :key="tag.key" class="compact-tag" :aria-label="'移除 '+tag.value" @click="dismiss(tag.key)">
        {{ tag.value }} <X :size="13" />
      </button>
    </div>
    <div class="caption">
      <span class="readout" :class="{ paused:frozen }">
        <i />{{ frozen ? '已暂停列表刷新' : '最近 100 条访问记录' }}
      </span>
      <span>显示 <b>{{ rows.length }}</b> / {{ logs.length }} 条</span>
      <button v-if="errors" class="error-toggle" :aria-pressed="filters.status === 'error'" @click="toggleErrors">错误 <b class="danger">{{ errors }}</b></button>
      <select v-if="grpcStatuses.length || filters.grpcStatus" v-model="filters.grpcStatus" aria-label="按 gRPC 状态筛选">
        <option value="">不限 gRPC 状态</option>
        <option value="all">仅 gRPC 调用</option>
        <option v-for="code in grpcStatuses" :key="code" :value="code">gRPC {{ grpcLabel(code) }}</option>
      </select>
      <button v-if="hasFilters" class="link" @click="clearFilters"><X :size="13"/>清除筛选</button>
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
          <td class="service" :title="[row.service, serviceNote(row)].filter(Boolean).join(' · ')">
            <template v-if="row.service">
              <button class="focus" @click="filters.service=row.service">{{ row.service }}</button>
              <small v-if="serviceNote(row)" class="note">{{ serviceNote(row) }}</small>
              <small v-if="side(row)" :class="side(row).endsWith('灰度') ? 'canary' : 'primary'">{{ side(row) }}</small>
            </template>
            <span v-else>—</span>
          </td>
          <td class="revision mono">
            <button v-if="version(row)" class="focus" @click="filters.revision=version(row)">v{{ row.revision }}</button>
            <span v-else>—</span>
          </td>
          <td class="status">
            <button class="badge mono" :class="row.status >= 500 ? 'bad' : failed(row) || row.reason==='aggregate_partial' ? 'warn' : 'ok'"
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
          <td class="upstream mono" :title="row.upstream">
            <button v-if="hasUpstream(row)" class="focus" :aria-label="'筛选上游地址 '+row.upstream"
                    @click="filters.upstream=row.upstream">{{ row.upstream }}</button>
            <span v-else>—</span>
          </td>
        </tr>
      </tbody>
    </table>
    <div v-else-if="!target?.requestId || matches.length" class="blank" role="status">
      <ListFilter :size="23" />
      <b>{{ logs.length ? '没有符合筛选条件的记录' : '暂无访问记录' }}</b>
      <span>{{ logs.length ? '请调整搜索词或筛选条件。' : '网关完成请求或转发后，记录会显示在这里。' }}</span>
    </div>
    <RequestDiagnosis v-if="selected" :row="selected.row" :side="selected.side" :decision="selected.decision"
                      :focused="!!target?.requestId"
                      :route-note="selected.routeNote" :service-note="selected.serviceNote"
                      :time="displayTime(selected.row.time)" :duration="duration(selected.row.durationMs)"
                      @close="selected=undefined" @scope="similar"/>
  </section>
</template>

<style scoped>
.log-panel { overflow:hidden; container:log / inline-size; font-variant-numeric:tabular-nums }
.snapshot,.snapshot > div { display:flex; flex-wrap:wrap; gap:4px 12px; align-items:center }
.snapshot { margin:16px 20px 0; padding:9px 14px; color:var(--muted); background:linear-gradient(116deg,#f0f6ff,#f7faff); border:1px solid #dce8ff; border-radius:10px; font-size:12px; line-height:1.6; justify-content:space-between }
.snapshot strong { color:var(--text); font-size:13px; font-weight:600 }
.snapshot b { color:#a54431; font-weight:550 }
.snapshot button { color:var(--blue); gap:3px; font-size:12px; min-height:28px }
.snapshot button:hover { text-decoration:underline; text-underline-offset:3px }
.request,.no-id { margin:16px 20px 0; border-radius:10px; border:1px solid #dce8ff; background:linear-gradient(116deg,#f0f6ff,#f7faff); color:#44587b; font-size:13px; padding:10px 14px; overflow-wrap:anywhere }
.request > div { display:flex; flex-wrap:wrap; align-items:center; gap:5px 16px }
.request b { color:var(--text); min-width:0; flex:1 }
.request .icon-btn { width:28px; height:28px; margin-right:-5px }
.request code { color:#2d4c83; font-size:12px; user-select:all }
.request p { margin-top:6px; line-height:1.6; font-size:12px }
.request-actions button { min-height:30px; font-size:12px; color:var(--blue); font-weight:550; gap:5px }
.request-actions button:hover:not(:disabled) { text-decoration:underline; text-underline-offset:3px }
.compact-controls,.constraints .compact-tag,.constraints.tags-only { display:none }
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
.constraints button span { min-width:0; white-space:normal; text-align:left }
.constraints button svg { flex:none }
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
  .compact-controls { display:grid; grid-template-columns:1fr 1.35fr; grid-column:1/-1; gap:8px }
  .compact-controls button { padding:0 6px; font-size:13px; gap:5px }
  .compact-controls button[aria-pressed=true],.compact-controls button[aria-expanded=true] { color:var(--blue); background:var(--soft); border-color:#cbdfff }
  .compact-controls b { font-size:12px; color:var(--blue); background:var(--soft); border-radius:9px; padding:0 5px }
  .log-panel:not(.expanded) .filters label:not(.lookup),.log-panel:not(.expanded) .actions,
  .log-panel:not(.expanded) .caption select,.caption .error-toggle { display:none }
  .request,.no-id,.snapshot { margin:14px 14px 0; padding:9px 12px }
  .constraints.tags-only { display:flex }
  .constraints .compact-tag { display:inline-flex }
  .constraints button { min-height:26px; gap:4px }
  .constraints,.manual { padding-inline:14px }
  .caption { padding-block:10px }
  table,tbody { display:block }
  thead { display:none }
  tr { display:grid; grid-template-columns:auto minmax(0,1fr) auto; grid-template-areas:'time time status' 'method route route' 'service service revision' 'upstream upstream elapsed'; align-items:center; padding:14px; gap:6px 10px }
  tbody tr td[class] { width:auto; white-space:normal; overflow-wrap:anywhere; padding:0; overflow:visible }
  td.time { grid-area:time }
  td.method { grid-area:method; align-self:start; line-height:20px; max-width:20cqw }
  td.status { grid-area:status; justify-self:end; text-align:right; max-width:35cqw }
  .cause { margin-left:auto }
  .route { grid-area:route }
  .service { grid-area:service; display:flex; flex-wrap:wrap; align-items:center; min-width:0; gap:2px 6px }
  .service .note::before { content:'· '; font-weight:600 }
  .revision { grid-area:revision; place-self:start end }
  .service .focus,.upstream .focus { white-space:normal; overflow-wrap:anywhere }
  .upstream .focus { display:inline; font:inherit }
  .trace,.cause,small,.canary,.primary { font-size:12px }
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
  .caption { justify-content:space-between }
}
@container log (width < 340px) {
  .track { display:none }
  .caption { column-gap:8px }
  .filters select { padding-inline:4px 16px }
  .filters label:not(.lookup) svg { right:3px; width:11px }
}
</style>
