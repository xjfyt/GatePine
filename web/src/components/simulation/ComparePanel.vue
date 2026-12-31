<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { ChevronDown, Download, FileUp, GitCompareArrows, LoaderCircle, Trash2 } from 'lucide-vue-next'
import type { Config, Context } from '../../types'
import { ApiError } from '../../client'
import Decision from './Decision.vue'
import { useSamples } from './session'
import {
  exportSamples, fileLimit, headerNames, hideQuery, importSamples, mergeSamples, queryNames,
  sampleLimit, site, type Comparison, type Sample,
} from './samples'

const props = defineProps<{ ctx:Context, proposal?:{baseRevision:number, config:Config}, disabled:boolean }>()
const emit = defineEmits<{ fill:[sample:Sample], conflict:[message:string] }>()
const samples = useSamples(props.ctx)
const file = ref<HTMLInputElement>()
const expanded = ref(false)
const currentSite = ref('')
const differences = ref(false)
const head = ref<HTMLElement>()
const selected = ref<number>()
const busy = ref(false)
const locked = computed(()=>props.disabled || busy.value)
const failure = ref('')
const note = ref('')
const report = shallowRef<Comparison>()
const sites = computed(()=>[...new Set(samples.value.map(site))])
const rows = computed(()=>samples.value.map((sample,index)=>({
  sample, index, group:site(sample), result:report.value?.results[index],
})).filter(row=>(!currentSite.value || row.group===currentSite.value) && (!differences.value || row.result?.changed)))
const changed = computed(()=>report.value?.results.filter(row=>row.changed).length ?? 0)

// The report belongs to one exact sample sequence and proposal. Discard late
// responses on edits, sign-out or close, including an overlapping file read.
let epoch = 0
function reset() {
  epoch++
  busy.value = false
  report.value = undefined
  selected.value = undefined
  differences.value = false
  note.value = failure.value = ''
}
watch(samples,reset,{flush:'sync'})
// The two hosts already observe their drafts. Don't walk a large route
// table a second time for a folded panel.
watch([()=>props.ctx.revision, ()=>props.proposal],reset)
onBeforeUnmount(reset)

function accept(merged:Sample[]) {
  const count = merged.length - samples.value.length
  if (count) {
    samples.value = merged
    currentSite.value = ''
  }
  expanded.value = true
  failure.value = ''
  note.value = count ? '已加入 ' + count + ' 条样例。' : '样例已存在，无需重复加入。'
}
function add(sample:Sample) {
  if (locked.value) return
  expanded.value = true
  try { accept(mergeSamples(samples.value,[sample])) }
  catch (err) { note.value = ''; failure.value = (err as Error).message }
  void nextTick(()=>head.value?.scrollIntoView({block:'nearest'}))
}
defineExpose({add,busy,reset})
function remove(index:number) {
  samples.value = samples.value.filter((_,i)=>i!==index)
  if (!sites.value.includes(currentSite.value)) currentSite.value = ''
}
function download() {
  const link = document.createElement('a')
  const url = URL.createObjectURL(new Blob([exportSamples(samples.value)],{type:'application/json'}))
  link.href = url
  link.download = 'gatepine-samples.json'
  link.click()
  setTimeout(()=>URL.revokeObjectURL(url),500)
}
async function load(event:Event) {
  const picker = event.target as HTMLInputElement
  const item = picker.files?.[0]
  picker.value = ''
  if (!item || locked.value) return
  const id = ++epoch
  busy.value = true
  note.value = failure.value = ''
  try {
    if (item.size > fileLimit) throw new Error('样例文件不能超过 1 MiB。')
    const text = await item.text()
    if (id === epoch) accept(importSamples(samples.value,text))
  } catch (err) {
    if (id === epoch) failure.value = (err as Error).message
  } finally { if (id === epoch) busy.value = false }
}
async function run() {
  if (locked.value || !samples.value.length) return
  reset()
  expanded.value = true
  currentSite.value = ''
  busy.value = true
  const id = epoch
  const {baseRevision,config} = props.proposal || {baseRevision:props.ctx.revision,config:props.ctx.config}
  try {
    const value = await props.ctx.api<Comparison>('/simulate/compare','POST',{baseRevision,config,samples:samples.value})
    if (id !== epoch) return
    if (value?.baseRevision !== baseRevision || !Array.isArray(value.results) ||
      value.results.length!==samples.value.length || value.results.some(row=>!row?.before || !row.after ||
        typeof row.changed!=='boolean' || !Array.isArray(row.changes)))
      throw new Error('对照结果与本次样例不符，请重新对照。')
    report.value = value
    const index = value.results.findIndex(row=>row.changed)
    selected.value = index<0 ? undefined : index
  } catch (err) {
    if (id !== epoch) return
    failure.value = (err as Error).message
    if (err instanceof ApiError && err.status===409) emit('conflict',err.message)
  } finally { if (id === epoch) busy.value = false }
}
</script>

<template>
  <div class="samples">
    <div class="head" ref="head">
      <button type="button" class="toggle" :aria-expanded="expanded" @click="expanded=!expanded">
        <GitCompareArrows :size="16" aria-hidden="true"/>发布样例
        <span class="muted">{{ samples.length }} / {{ sampleLimit }}</span>
        <ChevronDown :size="14" class="chevron" aria-hidden="true"/>
      </button>
      <button v-if="samples.length" class="btn small run" type="button" :disabled="locked" @click="run">
        <LoaderCircle v-if="busy" class="gp-spin" :size="14" aria-hidden="true"/>对照全部
      </button>
    </div>
    <div v-if="report" class="summary" :class="{changed}">
      <span role="status">生效 v{{ report.baseRevision }} 与草案 · {{ report.results.length }} 条中 {{ changed }} 条有变化</span>
      <button v-if="expanded && changed && changed<report.results.length" type="button" :aria-pressed="differences"
        @click="differences=!differences;selected=undefined">只看变化</button>
    </div>
    <div v-if="expanded" class="body">
      <p v-if="!samples.length">{{ proposal ? '在路由试算中加入样例，或导入样例文件后再对照。' : '用上方的测试条件加入样例，发布前可再次对照。' }}</p>
      <p v-if="note" role="status">{{ note }}</p>
      <p v-if="failure" role="alert" class="error">{{ failure }}</p>
      <div class="tools">
        <select v-if="sites.length>1" v-model="currentSite" aria-label="筛选样例站点" @change="selected=undefined">
          <option value="">全部站点</option>
          <option v-for="group in sites" :key="group" :value="group">{{ group }}</option>
        </select>
        <span class="spacer"/>
        <input ref="file" type="file" accept=".json,application/json" hidden style="display:none" @change="load"/>
        <button type="button" :disabled="locked" @click="file?.click()"><FileUp :size="14"/>导入样例</button>
        <button type="button" :disabled="locked || !samples.length" @click="download"><Download :size="14"/>导出全部</button>
      </div>
      <p v-if="!rows.length && samples.length" class="muted">所选站点的样例均无变化。</p>
      <div v-if="rows.length" class="rows">
        <div v-for="{sample,index,group,result} in rows" :key="index" class="row">
          <div class="item">
            <button type="button" class="inspect" :aria-expanded="selected===index" @click="selected=selected===index ? undefined : index">
              <span class="line">
                <span class="muted">{{ index+1 }} · {{ group }}<template v-if="sample.peerIp"> · {{ sample.peerIp }}</template></span>
                <code v-if="sample.method" :title="sample.path">{{ sample.method }} {{ sample.path }}</code>
              </span>
              <span v-if="result" class="badge" :class="{warn:result.changed}">{{ result.changed?'有变化':'一致' }}</span>
              <ChevronDown :size="14" class="chevron" aria-hidden="true"/>
            </button>
            <button v-if="!proposal" type="button" class="fill" :disabled="locked" @click="emit('fill',sample)">填入</button>
            <button type="button" class="icon-btn" :disabled="locked" :aria-label="'移除第 '+(index+1)+' 条样例'" @click="remove(index)">
              <Trash2 :size="14" aria-hidden="true"/>
            </button>
          </div>
          <div v-if="selected===index" class="detail">
            <p v-if="sample.path.length>24"><code>{{ sample.path }}</code></p>
            <div class="conditions">
              <span v-for="(val,key) of sample.headers" :key="'h'+key">{{ key }} · {{ val }}</span>
              <span v-if="hideQuery(result) && Object.keys(sample.query).length">查询参数已隐藏</span>
              <template v-else>
                <span v-for="(val,key) of sample.query" :key="'q'+key">{{ key }}={{ val }}</span>
              </template>
            </div>
            <template v-if="result">
              <p v-if="result.changes.length" class="changed">{{ result.changes.join('。') }}。</p>
              <div class="pair">
                <div><strong>生效 v{{ report?.baseRevision }}</strong><Decision :result="result.before" compare/></div>
                <div><strong>草案</strong><Decision :result="result.after" compare/></div>
              </div>
            </template>
            <p v-else>点击“对照全部”查看两侧判定。试算不访问上游。</p>
          </div>
        </div>
      </div>
      <div class="hint">
        <p>样例仅保留到刷新或退出。请使用虚构数据，导出文件为明文。</p>
        <details>
          <summary>可用字段</summary>
          <p>请求头 · {{ headerNames.join('、') }}</p>
          <p>查询参数 · {{ queryNames.join('、') }}</p>
        </details>
      </div>
    </div>
  </div>
</template>

<style scoped>
.samples{border:1px solid var(--line);border-radius:11px;overflow-wrap:anywhere;font-size:12px;background:var(--panel)}
.head,.toggle,.tools,.item,.inspect{display:flex;align-items:center;gap:9px}
.head{scroll-margin-block:90px;padding:5px 12px;justify-content:space-between;flex-wrap:wrap;background:var(--hover);border-radius:11px}
.toggle{font-size:13px;font-weight:620;min-height:34px;color:var(--navy);gap:6px}
.toggle span{font-weight:450;font-size:12px}
[aria-expanded=true]>.chevron{transform:rotate(180deg)}
.run,.fill,.tools button,summary{color:var(--blue);font-weight:550}
.summary{display:flex;align-items:center;justify-content:space-between;flex-wrap:wrap;gap:6px;color:var(--navy);padding:6px 12px}
.summary button{border:1px solid #eed6aa;min-height:28px;border-radius:6px;padding:0 8px}
.summary button[aria-pressed=true]{color:#fff;background:#88520d;border-color:#88520d}
.changed{background:#fff5e4;color:#855007}
.body{padding:10px 12px;display:grid;grid-template-columns:minmax(0,1fr);gap:8px;align-items:start}
.error{color:var(--danger)}
.tools{flex-wrap:wrap;gap:12px}
.tools button,.fill{min-height:30px}
.tools select{flex:1 1 160px;max-width:240px;text-overflow:ellipsis}
.row+.row{border-top:1px solid var(--subline)}
.item{gap:4px}
.inspect{min-width:0;flex:1;justify-content:flex-start;text-align:left;padding:8px 4px}
.line{display:grid;gap:3px;flex:1;min-width:0}
.line code{white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.inspect:hover code{color:var(--blue)}
.fill{padding:0 5px}
.detail{padding:0 4px 10px}
.conditions{display:flex;gap:2px 12px;flex-wrap:wrap;color:var(--muted)}
.conditions:not(:empty){margin-bottom:6px}
.detail p{margin:0 0 6px}
.detail p.changed{border-radius:6px;padding:5px 8px}
.pair{display:grid;gap:6px;grid-template-columns:repeat(2,minmax(0,1fr))}
.pair>div{padding:9px 11px;border:1px solid var(--line);border-radius:9px}
.pair>div+div{background:#f5f8ff;border-color:#dbe7ff}
.pair strong{display:block;font-size:12px;margin-bottom:6px;color:var(--navy)}
.hint{font-size:12px;color:var(--muted)}
summary{cursor:pointer;min-height:24px;display:list-item;margin-top:4px}
@media(max-width:560px) {
  .pair{grid-template-columns:minmax(0,1fr)}
  .tools select{max-width:none;flex-basis:100%}
  .head{gap:5px;padding-inline:9px}
  .inspect{display:grid;grid-template-columns:minmax(0,1fr) auto;gap:5px}
  .inspect .badge{grid-area:2/1;justify-self:start}
  .inspect .chevron{grid-area:1/2}
}
</style>
