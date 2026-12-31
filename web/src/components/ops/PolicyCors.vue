<script setup lang="ts">
import { AlertCircle, Check, Globe2, ShieldCheck } from 'lucide-vue-next'
import type { CorsDraft } from './PolicyRules'
const props = defineProps<{ draft:CorsDraft; readOnly:boolean }>()
const options = [
  {id:'off',label:'关闭'},
  {id:'specific',label:'指定来源'},
  {id:'all',label:'所有来源'},
] as const
function choose(mode:CorsDraft['mode']) {
  if (props.readOnly) return
  props.draft.mode = mode
  if (mode==='all') props.draft.credentials = false
}
</script>

<template>
  <div class="cors-setting ops-stack">
    <div class="mode" role="group" aria-label="跨域访问范围">
      <button v-for="option in options" :key="option.id" type="button" :aria-pressed="draft.mode===option.id"
        :disabled="readOnly" @click="choose(option.id)">
        <Check v-if="draft.mode===option.id" :size="14"/>{{ option.label }}
      </button>
    </div>
    <div v-if="draft.mode==='off'" class="note">
      <Globe2 :size="17"/><span>当前策略不处理跨域请求。选择「指定来源」配置一个或多个站点，或允许所有来源访问公开资源。</span>
    </div>
    <template v-else>
      <label v-if="draft.mode==='specific'">允许的来源
        <textarea v-model="draft.origins" :readonly="readOnly" spellcheck="false" rows="3" placeholder="https://portal.example.com&#10;https://admin.example.com:8443"></textarea>
        <span class="ops-tip">最多 64 项，每行一个 HTTP(S) 来源，不含路径、默认端口或尾斜线。</span>
      </label>
      <div v-else class="note warning">
        <AlertCircle :size="17"/><span>通配符 * 仅适用于公开资源。此模式不允许携带凭据。</span>
      </div>
      <label>预检请求头白名单
        <textarea v-model="draft.headers" :readonly="readOnly" spellcheck="false" rows="2" placeholder="Content-Type, Authorization, X-Request-ID"></textarea>
        <span class="ops-tip">最多 64 项，用逗号或换行分隔。留空时允许任意合法头名称。</span>
      </label>
      <div class="ops-grid settings">
        <label>预检缓存时间（秒）
          <input type="number" v-model.number="draft.maxAge" :readonly="readOnly" min="0" max="86400" step="1"/>
          <span class="ops-tip">0–86400 秒。填 0 则不指定缓存时间。</span>
        </label>
        <label class="credential op-check">
          <input type="checkbox" v-model="draft.credentials" :disabled="readOnly || draft.mode==='all'"/>
          <span>允许携带凭据<span class="ops-tip">仅适用于可信的指定来源。</span></span>
        </label>
      </div>
      <div class="note"><ShieldCheck :size="16"/><span>请求方法由绑定路由决定。跨域设置独立于 IP 访问限制和 API Key 校验。</span></div>
    </template>
  </div>
</template>

<style scoped>
.cors-setting {gap:14px}
.mode {display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:7px}
.mode button {font-size:13px;padding:9px 2px;border:1px solid var(--line);border-radius:8px;color:var(--muted)}
.mode button[aria-pressed=true] {border-color:#b8cdf5;background:var(--soft);color:var(--blue);font-weight:600}
.mode button:not(:disabled):hover {border-color:#b8cdf5}
.mode button:disabled {opacity:1}
textarea {font-family:ui-monospace,Menlo,Consolas,monospace;line-height:1.65}
.note {display:flex;align-items:flex-start;gap:8px;padding:11px 13px;background:var(--hover);color:var(--navy);border-radius:8px;font-size:12px;line-height:1.65}
.note svg {margin-top:2px}
.note.warning {background:#fff6e9;color:#945408}
.settings {align-items:center}
.credential {padding:12px;border-radius:9px;border:1px solid var(--line)}
.credential:has(:checked) {border-color:#b8cdf5;background:var(--hover)}
.credential input {flex:none}
@media(max-width:450px) {
  .cors-setting {gap:11px}
  .cors-setting textarea {font-size:12px;line-height:1.45}
  .mode button {font-size:12px;gap:2px;padding:7px 2px}
  .settings {gap:10px}
  .credential {padding:9px;order:-1}
  .credential .ops-tip {display:inline;margin-left:9px}
  .mode button:focus-visible {outline:2px solid var(--blue)}
  .mode button svg {display:none}
}
</style>
