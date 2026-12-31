<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, shallowRef } from 'vue'
import { Download, GitCompareArrows, LoaderCircle, RefreshCw } from 'lucide-vue-next'
import type { Config, Context, Preview, Revision } from '../../types'
import { ownsDraft, type PausedDraft } from './DraftRecovery'
import { compare, equal, type Change, type Choice } from '../merge/merge'
import Changes from '../merge/Changes.vue'

const props = defineProps<{ctx:Context; draft:PausedDraft; initial:Revision; kind:'edit'|'restore'|'file'}>()
const emit = defineEmits<{finish:[current:Revision,config?:Config]}>()
const panel = ref<HTMLDialogElement>()
const downloaded = ref(false)
const current = shallowRef(props.initial)
const solve = shallowRef<ReturnType<typeof compare>>()
const choices = reactive(new Map<string,Choice>())
const plan = computed(()=>solve.value?.(choices))
const busy = ref<'loading'|'saving'|''>('')
const error = ref('')
const notice = ref('')
const checked = ref(false)
const confirmed = ref(false)
const reviewPage = ref(1)
const reviewRows = computed(()=>plan.value?.review.slice((reviewPage.value-1)*12,reviewPage.value*12))
const reviewPages = computed(()=>Math.ceil((plan.value?.review.length ?? 0)/12))
const ready = computed(()=>plan.value?.config && !busy.value &&
  (!plan.value.review.length || checked.value) && (props.kind!=='file' || confirmed.value))
const canContinue = () => panel.value?.open && ownsDraft(props.draft,location.origin,props.ctx)
onMounted(() => { panel.value?.showModal(); void load() })
onBeforeUnmount(() => panel.value?.close())

async function load(changed=false) {
  busy.value='loading'
  error.value=''
  notice.value=changed?'线上配置再次变化，已清空之前的选择。请重新比较。':''
  solve.value=undefined
  choices.clear()
  reviewPage.value=1
  checked.value=confirmed.value=false
  try {
    const live = await props.ctx.api<Revision>('/config')
    if (!canContinue()) return
    current.value = live
    const draft = props.draft
    if (live.revision<draft.revision) throw new Error('当前版本早于原基线，请核对实例和发布历史。')
    const base = JSON.parse(draft.baseline)
    const historical = live.revision===draft.revision ? live :
      await props.ctx.api<Revision>('/revisions/'+draft.revision)
    if (!canContinue()) return
    if (historical.revision!==draft.revision || !equal(historical.config,base)) {
      throw new Error('原基线与实例中的配置不符，请导出草案后手动核对。')
    }
    solve.value=compare(base,JSON.parse(draft.content),live.config)
  } catch (e) { error.value=(e as Error).message }
  finally { busy.value='' }
}
function choose(item:Change,side:Choice) {
  if (busy.value || choices.get(item.key)===side) return
  // Revisiting a deletion can change the IDs in an order conflict. Do not
  // retain obsolete list keys or restore an earlier decision implicitly.
  if (!item.field) {
    for (const prev of plan.value?.conflicts ?? []) {
      if (prev.field==='顺序') choices.delete(prev.key)
    }
  }
  choices.set(item.key,side)
  reviewPage.value=1
  checked.value=confirmed.value=false
  error.value=''
}
async function apply() {
  if (!ready.value || !canContinue()) return
  busy.value='saving'
  error.value=''
  const live = current.value
  try {
    const report = await props.ctx.api<Preview>('/preview','POST',{
      baseRevision:live.revision,config:plan.value!.config,
    })
    if (!report.config) throw new Error('服务端没有返回校验后的配置，未替换草案。')
    const latest = await props.ctx.api<Revision>('/config')
    if (!canContinue()) return
    if (latest.revision!==live.revision || !equal(latest.config,live.config)) {
      await load(true)
      return
    }
    emit('finish',latest,report.config)
  } catch (e) {
    if ((e as {status?:number}).status===409 && canContinue()) await load(true)
    else error.value=(e as Error).message
  } finally { busy.value='' }
}
function cancel() {
  if (props.kind!=='restore' || window.confirm('丢弃后将无法恢复旧草案，确定继续吗？')) emit('finish',current.value)
}
function download() {
  const link = document.createElement('a')
  const url = URL.createObjectURL(new Blob([props.draft.content], { type:'application/json' }))
  link.href = url
  link.download = 'gatepine-v' + props.draft.revision + '-draft.json'
  link.click()
  downloaded.value = true
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}
</script>

<template>
  <dialog ref="panel" aria-labelledby="draft-title" aria-describedby="draft-detail" @cancel.prevent="cancel">
    <header>
      <div class="compare"><GitCompareArrows :size="20"/></div>
      <div>
        <h2 id="draft-title">{{ kind==='file'?'核对恢复副本':'比较并合并草案' }}</h2>
        <p id="draft-detail">原基线 v{{ draft.revision }} · 线上 v{{ current.revision }}</p>
      </div>
      <button class="icon-btn" aria-label="重新读取线上配置" title="重新读取线上配置并清空选择"
        :disabled="!!busy" @click="load()"><RefreshCw :size="16"/></button>
    </header>
    <section>
      <p v-if="busy==='loading'" role="status">正在核对线上版本和原始基线…</p>
      <p v-if="notice" class="warning" role="status">{{ notice }}</p>
      <template v-if="plan">
        <div class="summary">
          <b>{{ plan.unresolved ? plan.unresolved+' 项待选择' : '没有未解决的冲突' }}</b>
          <p>合并只保存到本地草案，生效前仍需重新预览发布。</p>
        </div>
        <Changes v-if="plan.conflicts.length" :items="plan.conflicts" :choices="choices" :disabled="!!busy" @choose="choose"/>
        <details v-if="plan.changes.length" :open="!plan.conflicts.length">
          <summary>{{ plan.changes.length }} 项可合并变化</summary>
          <Changes :items="plan.changes"/>
        </details>
        <div v-if="plan.review.length" class="warning">
          <b>核对共享资源和跨版本引用 · {{ plan.review.length }} 项</b>
          <ul :key="reviewPage" tabindex="0"><li v-for="path in reviewRows" :key="path">{{ path }}</li></ul>
          <div v-if="reviewPages>1" class="pages">
            <button class="btn small" :disabled="reviewPage===1" @click="reviewPage--">上一页引用</button>
            <span aria-live="polite">{{ reviewPage }} / {{ reviewPages }}</span>
            <button class="btn small" :disabled="reviewPage===reviewPages" @click="reviewPage++">下一页引用</button>
          </div>
          <label><input v-model="checked" :disabled="!!busy" type="checkbox">已核对这些引用的影响</label>
        </div>
        <label v-if="kind==='file'" class="warning">
          <input v-model="confirmed" :disabled="!!busy" type="checkbox">已核实副本来源和内容，同意用合并结果恢复草案
        </label>
      </template>
      <p v-if="downloaded" role="status">请确认文件已保存，再继续。</p>
      <p v-if="error || plan?.problem" class="failure" role="alert">{{ error || plan?.problem }}</p>
    </section>
    <footer>
      <button class="btn ghost" @click="download"><Download :size="14"/>导出旧草案</button>
      <button class="btn" :class="{danger:kind==='restore'}" @click="cancel">{{ kind==='restore'?'丢弃旧草案':'取消' }}</button>
      <button class="btn primary" :disabled="!ready" @click="apply">
        <LoaderCircle v-if="busy==='saving'" class="gp-spin" :size="14"/>校验并合并
      </button>
    </footer>
  </dialog>
</template>

<style scoped>
dialog{width:min(720px,94vw);max-width:none;max-height:92dvh;border:1px solid var(--line);border-radius:17px;padding:0;color:var(--text);box-shadow:0 18px 70px #0d2e6333}
dialog[open]{display:flex;flex-direction:column}
dialog::backdrop{background:#14284b55;backdrop-filter:blur(4px)}
header,footer,label{display:flex;align-items:center;gap:10px}
header,footer{padding:16px 22px;border-bottom:1px solid var(--line)}
header .icon-btn{margin-left:auto}
.compare{display:grid;place-items:center;flex:none;width:40px;height:40px;background:var(--soft);border-radius:11px;color:var(--blue)}
header p,.summary p{font-size:12px;color:var(--muted);margin-top:3px}
section{min-height:0;overflow-y:auto;display:grid;grid-template-columns:minmax(0,1fr);grid-auto-rows:max-content;gap:14px;padding:18px 22px;font-size:13px;overscroll-behavior:contain;overflow-wrap:anywhere}
.summary{padding:12px 14px;border-radius:10px;background:var(--soft);color:var(--blue)}
summary{cursor:pointer;width:fit-content;color:var(--blue);font-weight:550}
details[open] summary{margin-bottom:9px}
.failure,.warning{padding:11px 13px;background:#fff7eb;color:#854809;border-radius:10px}
.failure{background:#fff2f3;color:var(--danger)}
ul{padding-left:20px;max-height:118px;overflow:auto;margin:6px 0}
.pages{display:flex;align-items:center;gap:8px;font-size:12px;margin-bottom:10px}
label{cursor:pointer;gap:7px}
label input{width:16px;height:16px;flex:none;accent-color:var(--blue)}
footer{background:var(--hover);border-top:1px solid var(--line);border-bottom:none;flex-wrap:wrap;justify-content:flex-end}
footer .ghost{margin-right:auto}
@media(max-width:540px){header,footer,section{padding:12px}.compare{width:34px;height:34px}footer{gap:6px}footer .btn{font-size:12px;padding-inline:8px}}
@media(max-width:360px){footer .ghost{width:100%}}
</style>
