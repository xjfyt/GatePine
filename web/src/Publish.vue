<script setup lang="ts">
import { computed, nextTick, ref } from 'vue'
import { CircleAlert, CircleCheck, Download, FileJson, LoaderCircle, Send, TriangleAlert, X, FileUp, GitPullRequest, Undo2 } from 'lucide-vue-next'
import type { Config, Context, Preview, Revision } from './types'
import { ApiError } from './client'

const props = defineProps<{ctx: Context}>()
const emit = defineEmits<{published:[revision:Revision]}>()
const modal = ref<HTMLDialogElement>()
const result = ref<Preview>()
const busy = ref(false)
const phase = ref<'preview'|'discard'|'file'>('preview')
const error = ref('')
const reason = ref('')
const conflict = ref(false)
const raw = ref('')
let proposal: {config:Config;baseRevision:number}

const header = computed(() => ({
  preview: {icon:GitPullRequest, title:'预览发布', hint:'检查影响范围并记录本次发布的原因。'},
  discard: {icon:Undo2, title:'放弃草案', hint:'重新加载当前生效版本。'},
  file: {icon:FileJson, title:'配置文件', hint:'导出当前配置，或从 JSON 文件恢复草案。'},
})[phase.value])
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
  result.value = undefined
  conflict.value = false
  const {config,revision} = props.ctx
  proposal = {config:JSON.parse(JSON.stringify(config)),baseRevision:revision}
  if (mode === 'file') raw.value = JSON.stringify(config,null,2)
  await nextTick()
  modal.value?.showModal()
  if (mode === 'preview') await act('preview')
}
defineExpose({show})
function close() {
  if (busy.value) return
  modal.value?.close()
  raw.value = ''
}
function save() {
  const download = document.createElement('a')
  const url = URL.createObjectURL(new Blob([raw.value],{type:'application/json'}))
  download.href = url
  download.download = 'gatepine-v' + props.ctx.revision + (props.ctx.dirty?'-draft':'') + '.json'
  download.click()
  setTimeout(() => URL.revokeObjectURL(url),500)
}
async function act(mode:'preview'|'publish'|'discard'|'file') {
  if (busy.value) return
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
      result.value = await props.ctx.api<Preview>('/preview','POST',proposal)
      return
    } else {
      if (!result.value || !reason.value.trim()) return
      const current = await props.ctx.api<Revision>('/publish','POST',{...proposal,reason:reason.value.trim()})
      emit('published',current)
    }
    modal.value?.close()
    raw.value = ''
  } catch (e) {
    error.value = e instanceof SyntaxError ? '无法解析 JSON，请检查格式。' : (e as Error).message
    conflict.value = e instanceof ApiError && e.status === 409
  } finally { busy.value = false }
}
</script>

<template>
  <dialog ref="modal" aria-labelledby="gp-review-title" @cancel.prevent="close">
    <header>
      <div class="heading">
        <span><component :is="header.icon" :size="19"/></span>
        <div>
          <h2 id="gp-review-title">{{ header.title }}</h2>
          <p class="muted">{{ phase==='file' && ctx.role==='viewer' ? '导出当前生效版本的配置内容。' : header.hint }}</p>
        </div>
      </div>
      <button class="icon-btn" aria-label="关闭" :disabled="busy" @click="close"><X :size="18"/></button>
    </header>
    <form @submit.prevent="act(phase==='preview'?'publish':phase)">
      <section>
        <template v-if="phase==='preview'">
          <div class="summary"><span>基于配置 <b class="mono">v{{ ctx.revision }}</b></span>
            <span v-if="result" class="badge ok"><CircleCheck :size="14"/>预检通过</span>
          </div>
          <p v-if="busy&&!result"><LoaderCircle :size="15" class="gp-spin"/> 正在预检配置…</p>
          <template v-if="result">
            <div class="changes">
              <b>{{ result.changes.length }} 项变更</b>
              <p v-for="(change,i) in result.changes" :key="i"><span class="dot" :class="{removed:change.startsWith('移除')}"/>{{ change }}</p>
              <p v-if="!result.changes.length">资源标识未变更，请核对完整草案。</p>
            </div>
            <p v-for="(warning,i) in result.warnings" :key="i" class="warning"><TriangleAlert :size="15"/>{{ warning }}</p>
            <label>发布说明<textarea v-model="reason" maxlength="300" rows="2" required placeholder="简述改动原因，方便以后追溯"/></label>
          </template>
        </template>
        <template v-if="phase==='file'">
          <p>当前{{ ctx.dirty?'草案':'配置' }}可导出备份。配置包含策略和请求头，请妥善保管。证书与站点文件需另外备份。</p>
          <div class="json-tools">
            <span class="mono">JSON · v{{ ctx.revision }}</span>
            <label v-if="ctx.role!=='viewer'" class="btn small"><FileUp :size="14"/>选择文件
              <input type="file" accept=".json,application/json" :disabled="busy" @change="loadFile"/>
            </label>
          </div>
          <textarea aria-label="配置 JSON" class="mono json" :disabled="busy" v-model="raw" :readonly="ctx.role==='viewer'" spellcheck="false" autocomplete="off"/>
          <p v-if="ctx.role!=='viewer'" class="muted">粘贴完整配置后，先校验再替换当前草案。发布后才会生效。</p>
        </template>
        <p v-if="phase==='discard'">这会丢弃所有未发布改动，重新载入当前网关上的配置。此操作无法撤销。</p>
        <p v-if="error" role="alert" class="failure"><CircleAlert :size="15"/>{{ error }}</p>
        <p v-if="conflict" class="muted">请先导出草案，再放弃草案并基于最新版本编辑。</p>
      </section>
      <footer>
        <button v-if="phase==='file'" type="button" class="btn ghost" @click="save"><Download :size="15"/>导出</button>
        <span class="spacer"/>
        <button type="button" class="btn" :disabled="busy" @click="close">取消</button>
        <button v-if="phase==='preview'" class="btn primary" :disabled="busy||!result||conflict||!reason.trim()"><Send :size="15"/>确认发布</button>
        <button v-if="phase==='discard'" class="btn danger" :disabled="busy">确认放弃</button>
        <button v-if="phase==='file'&&ctx.role!=='viewer'" class="btn primary" :disabled="busy||!raw.trim()"><FileJson :size="15"/>校验并替换草案</button>
      </footer>
    </form>
  </dialog>
</template>

<style scoped>
dialog{padding:0;border:1px solid var(--line);border-radius:16px;width:min(580px,94vw);max-height:90dvh;color:var(--text);box-shadow:0 20px 80px #1026602b,0 1px 6px #132c590d;background:var(--panel)}
dialog[open]{display:flex;flex-direction:column}
dialog::backdrop{background:#10224960;backdrop-filter:blur(3px)}
form{display:flex;flex-direction:column;min-height:0}
header,footer,.heading,.summary,.json-tools,p{display:flex;align-items:center;gap:8px}
header,.summary,.json-tools{justify-content:space-between}
.heading{gap:12px}
.heading>span{display:grid;place-items:center;width:39px;height:39px;border-radius:10px;color:var(--blue);background:var(--soft);flex-shrink:0}
.heading p{font-size:12px;margin-top:3px}
header,footer{padding:17px 21px;border-bottom:1px solid var(--line)}
section{padding:21px;display:grid;grid-template-columns:minmax(0,1fr);gap:16px;font-size:13px;overflow-y:auto;overscroll-behavior:contain}
footer{border-top:1px solid var(--line);border-bottom:0;flex-wrap:wrap;background:var(--hover)}
textarea{margin-top:7px}
.summary .mono{padding:3px 6px;background:var(--soft);border-radius:4px;color:var(--blue)}
.changes{max-height:240px;overflow:auto;border:1px solid var(--line);border-radius:9px}
.changes b{display:block;padding:8px 12px;font-size:12px;font-weight:550;background:var(--bg);color:var(--muted)}
p{overflow-wrap:anywhere}
.changes p{padding:10px 12px;border-top:1px solid var(--subline)}
.dot{width:6px;height:6px;flex-shrink:0;border-radius:50%;background:var(--blue)}
.dot.removed{background:#e88c40}
.warning,.failure{padding:11px 12px;background:#fff6e9;border-radius:8px;color:#945408}
.failure{color:var(--danger);background:#fff2f3}
.json-tools{font-size:12px;color:var(--muted)}
.json-tools label{display:flex;align-items:center;gap:6px;position:relative;overflow:hidden}
.json-tools input{position:absolute;inset:0;opacity:0;cursor:pointer}
.json-tools label:focus-within{outline:2px solid var(--blue)}
.json{margin-top:-8px;padding:12px;font-size:12px;height:min(380px,44vh);white-space:pre;tab-size:2;background:var(--hover)}
@media(max-width:520px){
  section,header,footer{padding:14px}
  .heading{gap:9px}
  footer button.btn{padding-inline:9px;font-size:12px}
  footer .spacer{display:none}
  footer{justify-content:flex-end}
}
</style>
