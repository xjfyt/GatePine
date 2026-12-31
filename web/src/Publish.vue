<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import {
  ChevronLeft, ChevronRight, CircleAlert, CircleCheck, Download, FileJson, FileUp,
  GitPullRequest, ListFilter, LoaderCircle, Minus, Pencil, Plus, Send, TriangleAlert, Undo2, X,
} from 'lucide-vue-next'
import type { Config, Context, Preview, Revision } from './types'
import { ApiError } from './client'
import ComparePanel from './components/simulation/ComparePanel.vue'
import { affinityLabel } from './components/net/affinity'
import { hostSummary } from './components/net/ServiceLifecycle'
import { clearSamples } from './components/simulation/session'
import RecoveryCopy from './components/merge/RecoveryCopy.vue'
import { readCopy, type PausedDraft } from './components/ops/DraftRecovery'
import OperationNotice from './components/ops/OperationNotice.vue'
import SourceImpact from './components/ops/SourceImpact.vue'
import { checkOperation, reasonLength, submitOperation, type Verification } from './components/ops/Operation'

const props = defineProps<{ctx: Context;published:Config}>()
const emit = defineEmits<{published:[revision:Revision];merge:[draft?:PausedDraft]}>()
const modal = ref<HTMLDialogElement>()
const result = shallowRef<Preview>()
const busy = ref(false)
const phase = ref<'preview'|'discard'|'file'>('preview')
const error = ref('')
const reason = ref('')
const length = computed(() => reasonLength(reason.value))
const verification = shallowRef<Verification>()
const conflict = ref(false)
const raw = ref('')
const proposal = shallowRef<{config:Config;baseRevision:number}>()
const comparison = ref<InstanceType<typeof ComparePanel>>()
const stale = ref(false)

// Publish is mounted for the entire signed-in shell. Samples may follow
// page navigation, but never a login, account switch or permission change.
onBeforeUnmount(()=>clearSamples(props.ctx))
watch(()=>[props.ctx.username,props.ctx.draftOwnerId,props.ctx.role],()=>clearSamples(props.ctx),{flush:'sync'})
watch(()=>proposal.value && [props.ctx.revision,props.ctx.config],(next,last)=>{
  if (next && last) stale.value = true
},{deep:true})
function revisionConflict(message:string) {
  conflict.value = true
  error.value = message
}

const query = ref('')
const page = ref(1)
const pageSize = 20
const operations = {
  新增: {icon:Plus, tone:'added'},
  更新: {icon:Pencil, tone:'edited'},
  移除: {icon:Minus, tone:'removed'},
}
type Operation = keyof typeof operations
const filter = ref<Operation>()

// Keep the original report text when the server adds an unfamiliar change format.
const changes = computed(() => {
  const report = result.value
  if (!report || !proposal.value) return []
  const config = report.config ?? proposal.value.config
  const hints = new Map<string,{summary:string;note?:string;hostChanged?:boolean;redirect?:boolean}>()
  const sourceChanges = new Set(report.trustedProxyChanges)
  for (const l of config.listeners) {
    const source = l.trustedProxies?.length ? '可信代理 ' + l.trustedProxies.length + ' 项' : '使用直连 IP'
    hints.set('监听 · ' + l.id, {summary:sourceChanges.has(l.id) ? source : l.protocol.toUpperCase() + ' · ' + l.port})
  }
  const previousServices = new Map(props.published.services.map(s => [s.id,s]))
  for (const s of config.services) {
    const previous = previousServices.get(s.id)
    const paths = s.aggregatePaths?.length ? '聚合许可 ' + s.aggregatePaths.length + ' 项' : previous?.aggregatePaths?.length && '撤销聚合许可'
    const before = previous && hostSummary(previous)
    const after = hostSummary(s)
    const hostChanged = (before ?? '') !== after
    const host = hostChanged && previous
      ? (before || '回源 Host · 目标节点') + ' → ' + (after || '目标节点（取消自定义回源 Host）')
      : after
    const limits = [paths, host,
      s.maxInFlight && '并发 ' + s.maxInFlight, s.responseIdleMs && '空闲 ' + s.responseIdleMs + ' ms'].filter(Boolean)
    hints.set('服务 · ' + s.id, {hostChanged, summary:limits.join(' · ') || s.note || s.protocol.toUpperCase() + ' · ' + s.endpoints.length + ' 个节点', note:s.note})
  }
  const previousRoutes = new Map(props.published.routes.map(r => [r.id, r]))
  for (const r of config.routes) {
    const previous = previousRoutes.get(r.id)
    const match = (r.exactPath ? '精确 ' : '') + (r.pathPrefix || r.listenerId)
    const share = r.canaryServiceId ? ' · 灰度 ' + r.canaryPercent + '% → ' + r.canaryServiceId : ''
    const grouping = affinityLabel(r.affinity, !!r.canaryServiceId) || (previous?.affinity ? '移除分组设置' : '')
    const redirect = r.action === 'redirect'
      ? '重定向 ' + (r.redirectCode || 307) + ' · ' + (r.redirectKeepQuery ? '保留原查询参数' : '固定目标')
      : previous?.redirectKeepQuery && '不再保留原查询参数'
    const aggregate = r.aggregate && 'JSON 聚合 · ' + r.aggregate.sources.length + ' 个来源'
    const destination = r.action === 'redirect' ? ' → ' + r.redirect.split(/[?#]/, 1)[0] : ''
    const summary = [aggregate, redirect, match + share + destination, grouping, r.requestId && '请求 ID'].filter(Boolean).join(' · ')
    hints.set('路由 · ' + r.id, {summary, redirect:!!redirect, note:r.note})
  }
  for (const p of config.policies) {
    const removals = (p.removeRequestHeaders?.length || 0) + (p.removeResponseHeaders?.length || 0)
    const details = [p.consumers?.length && p.consumers.length + ' 个业务调用方', removals && '移除 ' + removals + ' 个头字段'].filter(Boolean)
    if (details.length || p.note) hints.set('策略 · ' + p.id, {summary:details.join(' · ') || p.note || '', note:p.note})
  }
  for (const t of config.aiTargets ?? []) {
    const details = [t.alias + ' → ' + t.model, t.task, t.tpm ? t.tpm.toLocaleString() + ' TPM' : ''].filter(Boolean)
    hints.set('AI 部署 · ' + t.id, {summary:details.join(' · ')})
  }
  return report.changes.map(text => {
    const match = /^(新增|更新|移除)(.+?) · (.+)$/.exec(text)
    const op = match?.[1] as Operation | undefined
    const hint = op && op !== '移除' ? hints.get(text.slice(op.length)) : undefined
    return {text, op, hint, kind:match?.[2], id:match?.[3]}
  })
})
const counts = computed(() => {
  const total = {新增:0, 更新:0, 移除:0}
  for (const change of changes.value) if (change.op) total[change.op]++
  return total
})
const showFilters = computed(() => Object.values(counts.value).some(n => n>0 && n<changes.value.length))
const filtered = computed(() => {
  const q = query.value.trim().toLowerCase()
  return changes.value.filter(c => (!filter.value || c.op===filter.value)
    && (!q || c.text.toLowerCase().includes(q) || c.hint?.summary.toLowerCase().includes(q)
      || c.hint?.note?.toLowerCase().includes(q)))
})
const visible = computed(() => {
  const q = query.value.trim().toLowerCase()
  return filtered.value.slice((page.value - 1)*pageSize,page.value*pageSize).map(change => ({
    ...change,
    detail:q && change.hint?.note?.toLowerCase().includes(q)
      ? (change.hint.hostChanged || change.hint.redirect ? change.hint.summary + ' · ' : '') + change.hint.note
      : change.hint?.summary,
  }))
})
const pages = computed(() => Math.ceil(filtered.value.length/pageSize))
const list = ref<HTMLElement>()
watch([query,filter], () => page.value = 1)
watch([query,filter,page], () => list.value?.scrollTo(0,0))

const header = computed(() => ({
  preview: {icon:GitPullRequest, title:'预览发布', hint:'核对变更范围，填写发布说明后切换配置。'},
  discard: {icon:Undo2, title:'放弃草案', hint:'重新加载网关当前生效的配置。'},
  file: {icon:FileJson, title:'配置文件', hint:'导出当前配置，或从 JSON 文件恢复草案。'},
})[phase.value])
function formatJson() {
  try {
    raw.value = JSON.stringify(JSON.parse(raw.value), null, 2)
    error.value = ''
  } catch {
    error.value = '无法整理 JSON，请检查格式。'
  }
}
async function loadFile(event: Event) {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  input.value = ''
  if (!file || busy.value || props.ctx.role==='viewer') return
  busy.value = true
  error.value = ''
  try {
    if (file.size>8*1024*1024) throw new Error('配置文件不能超过 8 MiB。')
    const text = await file.text()
    JSON.parse(text)
    raw.value = text
  } catch (err) {
    error.value = err instanceof SyntaxError ? '文件内容不是有效的 JSON。' : (err as Error).message
  } finally { busy.value = false }
}
async function show(mode:typeof phase.value) {
  if (busy.value) return
  phase.value = mode
  error.value = reason.value = ''
  filter.value = undefined
  query.value = ''
  page.value = 1
  result.value = undefined
  conflict.value = stale.value = false
  const {config,revision} = props.ctx
  if (mode === 'preview') proposal.value = {config:JSON.parse(JSON.stringify(config)),baseRevision:revision}
  if (mode === 'file') raw.value = JSON.stringify(config,null,2)
  await nextTick()
  modal.value?.showModal()
  if (mode === 'preview') await act('preview')
}
defineExpose({show})
function close() {
  if (busy.value) return
  clearModal()
}
function clearModal() {
  modal.value?.close()
  verification.value = undefined
  result.value = proposal.value = undefined
  raw.value = reason.value = ''
}
async function loadRecovery(file:File) {
  if (busy.value || props.ctx.dirty || props.ctx.role==='viewer') return
  busy.value = true
  try {
    const draft = await readCopy(file,location.origin,props.ctx)
    if (!modal.value?.open || props.ctx.dirty) return
    if (!window.confirm('打开这份副本进行比较？窗口内未载入的编辑会被清除。确认合并前不会替换草案。')) return
    clearModal()
    emit('merge',draft)
  } catch (e) { error.value = (e as Error).message }
  finally { busy.value=false }
}
function save() {
  const download = document.createElement('a')
  const url = URL.createObjectURL(new Blob([raw.value],{type:'application/json'}))
  download.href = url
  download.download = 'gatepine-v' + props.ctx.revision + (props.ctx.dirty || raw.value !== JSON.stringify(props.ctx.config,null,2) ? '-draft' : '') + '.json'
  download.click()
  setTimeout(() => URL.revokeObjectURL(url),500)
}
async function act(mode:'preview'|'publish'|'discard'|'file') {
  if (busy.value || (mode==='publish' && !verification.value && (stale.value || comparison.value?.busy))) return
  busy.value = true
  error.value = ''
  try {
    if ((mode==='publish'||mode==='file') && props.ctx.role==='viewer') return
    if (mode === 'discard') {
      await props.ctx.reload()
      props.ctx.toast('已加载服务器上的生效版本','success')
    } else if (mode === 'file') {
      const config:Config = JSON.parse(raw.value)
      if (!config || !['listeners','routes','services','certificates','policies'].every(k=>Array.isArray(config[k as keyof Config]))) {
        throw new Error('请使用包含全部资源列表的完整配置。')
      }
      const normalized = await props.ctx.api<Preview>('/preview','POST',{baseRevision:props.ctx.revision,config,reason:'导入配置'})
      if (!normalized.config) throw new Error('当前服务版本无法导入配置。')
      props.ctx.config = normalized.config
      props.ctx.toast('已用导入配置替换草案，待发布生效。','success')
    } else if (mode === 'preview') {
      result.value = await props.ctx.api<Preview>('/preview','POST',proposal.value)
      return
    } else {
      if (!result.value || !proposal.value || conflict.value || !length.value || length.value>300) return
      const outcome = verification.value
        ? await checkOperation(props.ctx,verification.value.recheck)
        : await submitOperation(props.ctx,{...proposal.value,reason:reason.value})
      if (!modal.value?.open) return
      if ('recheck' in outcome) {
        verification.value = outcome
        return
      }
      verification.value = undefined
      if ('blocked' in outcome) {
        conflict.value = true
        error.value = outcome.blocked
        return
      }
      emit('published',outcome.current)
    }
    clearModal()
  } catch (e) {
    verification.value = undefined
    error.value = e instanceof SyntaxError ? '无法解析 JSON，请检查格式。' : (e as Error).message
    conflict.value = e instanceof ApiError && e.status === 409
  } finally { busy.value = false }
}
</script>

<template>
  <dialog ref="modal" :class="phase" aria-labelledby="gp-review-title" aria-describedby="gp-review-description" @cancel.prevent="close">
    <header>
      <div class="heading">
        <span><component :is="header.icon" :size="20" aria-hidden="true"/></span>
        <div>
          <h2 id="gp-review-title">{{ header.title }}</h2>
          <p id="gp-review-description" class="muted">{{ phase==='file' && ctx.role==='viewer' ? '导出当前生效版本的配置内容。' : header.hint }}</p>
        </div>
      </div>
      <button class="icon-btn" aria-label="关闭" :disabled="busy" @click="close"><X :size="18"/></button>
    </header>
    <form @submit.prevent="act(phase==='preview'?'publish':phase)">
      <section :key="phase">
        <template v-if="phase==='preview'">
          <div class="summary">
            <span>基于配置 <b class="mono">v{{ proposal?.baseRevision }}</b></span>
            <div role="status">
              <span v-if="verification">待核对</span>
              <span v-else-if="result && !conflict && !stale" class="pass"><CircleCheck :size="15"/>预检通过</span>
              <span v-else-if="busy"><LoaderCircle :size="15" class="gp-spin"/>正在预检配置…</span>
            </div>
          </div>
          <template v-if="result">
            <div class="changes">
              <div class="changes-head">
                <b>{{ changes.length }} 项变更</b>
                <div v-if="showFilters" class="counts" role="group" aria-label="按操作筛选">
                  <template v-for="(count,op) in counts" :key="op">
                    <button v-if="count" type="button" :class="operations[op].tone" :aria-pressed="filter===op"
                        :title="filter===op ? '显示全部变更' : '只看' + op" @click="filter = filter===op ? undefined : op">
                      <component :is="operations[op].icon" :size="12" aria-hidden="true"/>{{ op }} {{ count }}
                    </button>
                  </template>
                </div>
              </div>
              <div v-if="changes.length>10" class="search">
                <ListFilter :size="15" aria-hidden="true"/>
                <input v-model="query" type="search" placeholder="搜索资源标识、类型或备注" aria-label="搜索变更" @keydown.enter.prevent/>
              </div>
              <div ref="list" class="items" role="region" aria-label="资源变更" tabindex="0">
                <div v-for="(change,i) in visible" :key="i" class="item">
                  <template v-if="change.op">
                    <span :class="operations[change.op].tone">
                      <component :is="operations[change.op].icon" :size="12" aria-hidden="true"/>{{ change.op }}
                    </span>
                    <span class="kind">{{ change.kind }}</span>
                    <code>{{ change.id }}</code>
                    <small v-if="change.hint" :class="{authority:change.hint.hostChanged, redirect:change.hint.redirect}"
                      :title="[change.hint.summary,change.hint.note].filter(Boolean).join(' · ')">{{ change.detail }}</small>
                  </template>
                  <p v-else>{{ change.text }}</p>
                </div>
                <p v-if="!changes.length" class="empty">预检未列出资源变更，请核对完整草案。</p>
                <p v-else-if="!visible.length" class="empty">没有匹配的变更。<button type="button" @click="query='';filter=undefined">清除筛选</button></p>
              </div>
              <div v-if="pages>1 || filter || query" class="pager">
                <span class="muted" aria-live="polite">共 {{ filtered.length }} 项</span>
                <template v-if="pages>1">
                  <button type="button" class="icon-btn" aria-label="上一页变更" :disabled="page===1" @click="page--"><ChevronLeft :size="15"/></button>
                  {{ page }} / {{ pages }}
                  <button type="button" class="icon-btn" aria-label="下一页变更" :disabled="page===pages" @click="page++"><ChevronRight :size="15"/></button>
                </template>
              </div>
            </div>
            <SourceImpact v-if="proposal && !stale" :base="published" :next="result.config ?? proposal.config"/>
            <div v-if="result.warnings.length || result.trustedProxyChanges?.length" class="warnings" role="region" aria-label="预检提示" tabindex="0">
              <p v-if="result.trustedProxyChanges?.length">
                <TriangleAlert :size="15"/>
                <span><b>{{ result.trustedProxyChanges.length }} 个监听器的来源判定将变化</b>。请确认前置代理逐跳追加或覆盖 X-Forwarded-For。</span>
              </p>
              <p v-for="(warning,i) in result.warnings" :key="i"><TriangleAlert :size="15"/>{{ warning }}</p>
            </div>
            <p v-if="stale && !verification" role="alert" class="failure">当前草案已变更，请关闭窗口后重新预览。</p>
            <ComparePanel v-else-if="proposal && !verification && !conflict" ref="comparison" :ctx="ctx"
              :proposal="proposal" :disabled="busy" @conflict="revisionConflict"/>
            <div>
              <div class="reason">
                <label for="gp-reason">发布说明</label>
                <small :class="length>300 ? 'over' : 'muted'">{{ length }} / 300</small>
              </div>
              <textarea id="gp-reason" v-model="reason" rows="2" required :aria-invalid="length>300"
                :disabled="busy || conflict || stale || !!verification" placeholder="记录改动原因，方便日后追溯"/>
              <p v-if="length>300" class="over" role="alert">发布说明最多 300 字，请精简后再发布。</p>
            </div>
            <OperationNotice v-if="verification" :check="verification"/>
          </template>
        </template>
        <template v-if="phase==='file'">
          <div class="editor">
            <div class="json-tools">
              <span>{{ ctx.dirty?'草案':'配置' }} <b class="mono">v{{ ctx.revision }}</b></span>
              <template v-if="ctx.role!=='viewer'">
                <button type="button" class="btn small ghost" :disabled="busy||!raw.trim()" @click="formatJson">整理格式</button>
                <label class="btn small"><FileUp :size="14"/>选择文件
                  <input type="file" accept=".json,application/json" :disabled="busy" @change="loadFile"/>
                </label>
              </template>
            </div>
            <textarea aria-label="配置 JSON" class="mono json" :disabled="busy" v-model="raw" :readonly="ctx.role==='viewer'"
              spellcheck="false" autocomplete="off" autocapitalize="off" @input="error='';conflict=false"/>
          </div>
          <RecoveryCopy v-if="ctx.role!=='viewer' && ctx.draftOwnerId" :ctx="ctx" :published="published" :disabled="busy" @load="loadRecovery"/>
          <div class="muted notes">
            <p v-if="ctx.role!=='viewer'">选择文件或粘贴完整 JSON。校验通过后将替换当前草案，发布后生效。</p>
            <p>仅配置，不含账号、证书与私钥、站点文件、环境密钥和插件状态。完整迁移请按恢复预检操作。</p>
          </div>
        </template>
        <p v-if="phase==='discard'">所有未发布的修改都会丢失，且无法撤销。需要保留副本时，请先取消并导出草案。</p>
        <p v-if="error" role="alert" class="failure"><CircleAlert :size="15"/>{{ error }}</p>
        <p v-if="conflict" class="muted">
          <button v-if="phase==='preview' && ctx.dirty && ctx.draftOwnerId && ctx.role!=='viewer'" type="button" class="btn small"
            :disabled="busy || comparison?.busy" @click="close();emit('merge')">比较并合并</button>
          请核对最新版本，保留草案后再继续。
        </p>
      </section>
      <footer>
        <button v-if="phase==='file'" type="button" class="btn ghost" :disabled="busy||!raw.trim()" @click="save"><Download :size="15"/>导出</button>
        <span class="spacer"/>
        <button type="button" class="btn" :disabled="busy" @click="close">取消</button>
        <button v-if="phase==='preview' && verification" class="btn primary" :disabled="busy">
          <LoaderCircle v-if="busy" :size="15" class="gp-spin"/>重新核对
        </button>
        <button v-else-if="phase==='preview'" class="btn primary" :disabled="busy||comparison?.busy||!result||conflict||stale||!length||length>300">
          <LoaderCircle v-if="busy&&result" :size="15" class="gp-spin"/><Send v-else :size="15"/>确认发布
        </button>
        <button v-if="phase==='discard'" class="btn danger" :disabled="busy">确认放弃</button>
        <button v-if="phase==='file'&&ctx.role!=='viewer'" class="btn primary" :disabled="busy||!raw.trim()">
          <LoaderCircle v-if="busy" :size="15" class="gp-spin"/><FileJson v-else :size="15"/>校验并替换草案
        </button>
      </footer>
    </form>
  </dialog>
</template>

<style scoped>
dialog {
  width:min(640px,94vw);
  max-width:none;
  max-height:92dvh;
  padding:0;
  color:var(--text);
  background:var(--panel);
  border:1px solid var(--line);
  border-radius:17px;
  box-shadow:0 26px 84px -16px #10266048,0 2px 8px #132c590c;
}
dialog.file { width:min(730px,94vw) }
dialog.discard { width:min(450px,94vw) }
dialog[open],form { display:flex;flex-direction:column }
dialog::backdrop { background:#0b1e425c;backdrop-filter:blur(4px) }
form { min-height:0 }
header,footer,.heading,.summary,.summary span,.reason,.json-tools,.pager,.changes-head,.counts,.search,.item span,.warnings p,.failure {
  display:flex;align-items:center;gap:8px
}
header,.summary,.reason,.changes-head { justify-content:space-between }
header,footer { padding:18px 23px;border-bottom:1px solid var(--line) }
.heading { gap:12px }
.heading>span {
  display:grid;
  place-items:center;
  width:40px;
  height:40px;
  border-radius:11px;
  color:var(--blue);
  background:var(--soft);
  flex-shrink:0;
}
.discard .heading>span { color:var(--danger);background:#fff1f1 }
.heading p { font-size:12px;margin-top:3px }
section {
  display:grid;
  grid-template-columns:minmax(0,1fr);
  grid-auto-rows:max-content;
  padding:20px 23px;
  gap:16px;
  font-size:13px;
  overflow-y:auto;
  overscroll-behavior:contain;
}
footer { border-top:1px solid var(--line);border-bottom:0;flex-wrap:wrap;background:var(--hover);padding-block:15px }
textarea { margin-top:7px;padding:10px 12px }
.reason label { font-weight:600 }
.reason small { font-size:12px }
.over { color:var(--danger) }
.summary { color:var(--muted) }
.summary .mono { padding:2px 7px;border-radius:5px;color:var(--blue);background:var(--soft) }
.summary .pass { color:#067863;font-weight:550;gap:5px }
.changes,.editor { border:1px solid var(--line);border-radius:11px;overflow:hidden }
.changes-head,.json-tools { background:var(--hover);padding:9px 14px;flex-wrap:wrap }
.changes-head b { font-weight:600 }
.counts { gap:4px;flex-wrap:wrap }
.counts button,.item span:first-child { padding:2px 6px;gap:3px;font-size:12px;font-weight:550;border-radius:5px }
.added { color:#067863;--tint:#eaf8f3 }
.edited { color:var(--blue);--tint:var(--soft) }
.removed { color:var(--danger);--tint:#fff1f1 }
.counts button:hover,.counts button[aria-pressed=true],.item span:first-child { background:var(--tint) }
.counts button[aria-pressed=true] { box-shadow:inset 0 0 0 1px currentColor }
.search { position:relative;border-top:1px solid var(--line) }
.search svg { position:absolute;left:14px;color:var(--muted) }
.search input { padding-left:37px;border:0;border-radius:0;height:39px;font-size:13px }
.search input:focus,.items:focus-visible,.json:focus { outline:0;box-shadow:inset 0 0 0 2px #5786ef88 }
.items { max-height:min(29dvh,252px);overflow:auto }
.item {
  display:grid;
  grid-template-columns:auto minmax(48px,auto) minmax(0,1fr) fit-content(34%);
  align-items:center;
  gap:10px;
  padding:9px 14px;
  border-top:1px solid var(--subline);
  overflow-wrap:anywhere;
}
.item:hover { background:var(--hover) }
.item .kind { color:var(--muted);font-size:12px }
.item code { font-size:12px }
.item small { color:var(--muted);font-size:12px;text-overflow:ellipsis;overflow:hidden;white-space:nowrap;text-align:right }
.item small.authority,.item small.redirect { grid-column:2/-1;text-align:left;white-space:normal;overflow-wrap:anywhere;line-height:1.55 }
.item p { grid-column:1/-1 }
.empty { border-top:1px solid var(--subline);padding:13px 14px;color:var(--muted) }
.empty button { color:var(--blue);margin-left:5px }
.pager { justify-content:flex-end;padding:4px 10px 4px 14px;min-height:34px;border-top:1px solid var(--line);font-size:12px }
.pager span { margin-right:auto }
p { overflow-wrap:anywhere;line-height:1.65 }
.warnings,.failure { padding:10px 13px;background:#fff7eb;border-radius:9px;color:#925305 }
.warnings { max-height:118px;overflow:auto;font-size:12px }
.warnings p,.failure { align-items:flex-start }
.warnings p+p { margin-top:6px }
.warnings svg,.failure svg { margin-top:2px }
.failure { color:var(--danger);background:#fff2f3 }
.json-tools { font-size:12px;color:var(--muted);gap:6px }
.json-tools span { margin-right:auto }
.json-tools label { display:flex;align-items:center;gap:6px;position:relative;overflow:hidden }
.json-tools input { position:absolute;inset:0;opacity:0;cursor:pointer }
.json-tools label:focus-within { outline:2px solid var(--blue) }
.json {
  height:min(380px,44vh);
  margin:0;
  padding:14px;
  border:0;
  border-top:1px solid var(--line);
  border-radius:0;
  white-space:pre;
  font-size:12px;
  line-height:1.7;
  tab-size:2;
}
.notes { font-size:12px }
.notes p+p { margin-top:4px }
@media(max-width:520px) {
  section,header,footer { padding:14px }
  .heading { gap:9px }
  .heading>span { width:34px;height:34px }
  .changes-head,.json-tools { padding:9px 10px }
  .item { grid-template-columns:auto minmax(40px,auto) minmax(0,1fr);padding:9px 10px;gap:3px 7px }
  .item small { grid-column:3;text-align:left }
  .counts { gap:2px }
  footer button.btn { padding-inline:9px;font-size:12px }
  footer .spacer { display:none }
  footer { justify-content:flex-end }
}
@media(max-height:460px) {
  header,footer { padding-block:9px }
  .heading p { display:none }
  section { padding-block:12px;gap:10px }
}
</style>
