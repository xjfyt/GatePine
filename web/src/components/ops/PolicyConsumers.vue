<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import { ArrowRight, KeyRound, Plus, Trash2, UsersRound } from 'lucide-vue-next'
import type { ConsumerRow } from './PolicyRules'

const props = defineProps<{ rows:ConsumerRow[]; others:number; aliases:string[]; readOnly:boolean }>()
const index = defineModel<number>('index', {required:true})
const single = defineModel<string>('single', {required:true})
const row = computed(() => props.rows[index.value])
const limit = computed(() => Math.min(64, 1024 - props.others))
const name = ref<HTMLInputElement>()
const confirming = ref(false)
watch(index, () => { confirming.value = false })

async function add() {
  if (props.readOnly || props.rows.length >= limit.value) return
  props.rows.push({id:'', note:'', keyEnvs:single.value, models:'', rpm:0, maxConcurrency:0, tpm:0})
  single.value = ''
  index.value = props.rows.length - 1
  await nextTick()
  name.value?.focus()
}
function remove() {
  if (props.readOnly || !confirming.value || !row.value) return
  props.rows.splice(index.value, 1)
  confirming.value = false
  index.value = Math.max(0, Math.min(index.value, props.rows.length - 1))
}
function allow(event: Event) {
  const select = event.target as HTMLSelectElement
  const alias = select.value
  select.value = ''
  if (props.readOnly || !row.value || !alias) return
  const current = row.value.models.split(/[,，\n]+/).map(v => v.trim()).filter(Boolean)
  if (!current.includes(alias)) row.value.models = [...current,alias].join('\n')
}
</script>

<template>
  <section v-if="!rows.length" class="intro">
    <span class="op-symbol"><UsersRound :size="19"/></span>
    <div>
      <strong>{{ single ? '当前共用一个 API Key' : '按应用授权与限流' }}</strong>
      <p class="ops-tip">为每个调用方分配独立凭据、并发上限、每分钟请求与 Token 额度和可用模型。授权适用于此策略绑定的所有路由。</p>
      <p v-if="single && !readOnly" class="ops-tip">转换时会把原变量名移到首个调用方。请先确认密钥值为 1–4096 个可见 ASCII 字符且不含空格。</p>
      <p v-if="!readOnly && !limit" class="ops-tip">全部策略合计已达 1024 个调用方。</p>
    </div>
    <button v-if="!readOnly" type="button" class="op-btn" :disabled="!limit" @click="add">
      <ArrowRight v-if="single" :size="15"/><Plus v-else :size="15"/>{{ single ? '转换为调用方' : '添加调用方' }}
    </button>
  </section>
  <template v-else-if="row">
    <div class="toolbar">
      <strong>调用方 <span>{{ rows.length }} / {{ limit }}</span></strong>
      <select v-if="rows.length > 1" aria-label="选择调用方" v-model.number="index">
        <option v-for="(c,i) in rows" :key="i" :value="i">{{ i+1 }} · {{ c.id || '待填写' }}{{ c.note ? ' · ' + c.note : '' }}</option>
      </select>
      <button v-if="!readOnly" type="button" class="op-btn compact" :disabled="rows.length >= limit" @click="add"><Plus :size="14"/>添加调用方</button>
      <button v-if="!readOnly" type="button" class="op-icon danger" aria-label="移除调用方" title="移除调用方" @click="confirming = true"><Trash2 :size="15"/></button>
    </div>
    <div v-if="confirming" class="confirm">
      <span>移除 {{ row.id || '当前调用方' }} 的全部凭据？{{ rows.length === 1 ? '此策略将停止校验调用密钥。' : '' }}</span>
      <button type="button" class="op-btn compact" @click="confirming = false">保留</button>
      <button type="button" class="op-btn compact danger" @click="remove">确认移除</button>
    </div>
    <div class="ops-grid">
      <label>调用方标识<input v-model.trim="row.id" ref="name" :readonly="readOnly" aria-label="调用方标识" maxlength="64" spellcheck="false" placeholder="billing-app"></label>
      <label>调用方备注<input v-model="row.note" :readonly="readOnly" aria-label="调用方备注" placeholder="例如，财务月报"></label>
    </div>
    <div class="ops-grid">
      <label>密钥环境变量名
        <textarea v-model="row.keyEnvs" aria-label="密钥环境变量名" rows="3" :readonly="readOnly" autocomplete="off" spellcheck="false" placeholder="GATEPINE_KEY_BILLING"></textarea>
        <span class="ops-tip">每行一个，最多 4 个。只填环境变量名，不填密钥值。轮换时可先并存新旧引用。</span>
      </label>
      <div class="models">
        <label>允许的模型别名
          <textarea v-model="row.models" aria-label="允许的模型别名" rows="3" :readonly="readOnly" spellcheck="false" placeholder="留空允许全部模型"></textarea>
          <span class="ops-tip">仅作用于 AI 路由的模型列表与调用。每行一个，最多 128 个。</span>
        </label>
        <select v-if="aliases.length && !readOnly" aria-label="添加已绑定模型别名" @change="allow">
          <option value="">从已绑定部署添加别名</option>
          <option v-for="alias in aliases" :key="alias" :value="alias">{{ alias }}</option>
        </select>
      </div>
    </div>
    <div class="quota" role="group" aria-label="调用方额度">
      <div>
        <label>每分钟请求数<input v-model.number="row.rpm" :readonly="readOnly" aria-label="每分钟请求数" type="number" min="0" max="1000000" step="1"></label>
        <label>并发上限<input v-model.number="row.maxConcurrency" :readonly="readOnly" aria-label="调用方并发上限" type="number" min="0" max="1000000" step="1"></label>
        <label>每分钟 Token 数<input v-model.number="row.tpm" :readonly="readOnly" aria-label="每分钟 Token 数" type="number" min="0" max="4294967295" step="1"></label>
      </div>
      <span class="ops-tip">各项填 0 表示不限。流式请求持续占用并发名额。Token 额度仅限制 AI 请求，按本窗口内已成功上报的用量判断，实际用量可能超出设定值。</span>
    </div>
    <p class="tip">
      <KeyRound :size="15"/>
      <span>通过 X-API-Key 认证，AI 路由也可用 Bearer。每个调用方跨绑定路由共享额度。模型列表计入请求数，回源重试不重复计数。保留标识轮换凭据时，额度不重置。</span>
    </p>
  </template>
</template>

<style scoped>
.intro,.toolbar,.confirm,.tip { display:flex; align-items:center; gap:9px; font-size:13px; min-width:0 }
.intro { background:linear-gradient(110deg,#f5f9ff,#fff); border:1px solid var(--line); border-radius:12px; padding:18px; gap:14px }
.intro .ops-tip { margin-top:5px }
.intro .op-btn,.toolbar .op-btn { color:var(--blue); margin-left:auto; flex:none }
.toolbar { flex-wrap:wrap }
.toolbar strong { white-space:nowrap }
.toolbar strong span { font-weight:450; color:var(--muted); font-size:12px; margin-left:3px; font-variant-numeric:tabular-nums }
.toolbar select { flex:1; min-width:0; max-width:100%; font-size:13px }
.confirm { flex-wrap:wrap; padding:10px 12px; color:#93501a; background:#fff5e8; border-radius:9px }
.confirm span { flex:1 1 220px }
.quota {border:1px solid var(--line); border-radius:10px; padding:12px 14px; background:var(--hover)}
.quota>div {display:grid; grid-template-columns:repeat(3,minmax(0,1fr)); gap:12px; margin-bottom:8px}
.quota label,.models { min-width:0 }
.ops-grid { align-items:start }
.models select { margin-top:8px; font-size:12px; max-width:100% }
textarea { font:13px/1.65 ui-monospace,Consolas,monospace }
.tip { align-items:flex-start; background:var(--hover); color:var(--navy); line-height:1.65; border-radius:8px; font-size:12px; padding:11px 13px }
.tip svg { flex:none; margin-top:2px }
@media (max-width:620px) {
  .quota>div {grid-template-columns:repeat(2,minmax(0,1fr)); gap:10px}
  .quota label:last-child {grid-column:1/-1}
  .intro { flex-wrap:wrap; padding:14px; align-items:flex-start; gap:10px }
  .intro>div { flex:1 1 150px }
  .intro .op-btn { width:100% }
  .toolbar select { flex-basis:100%; order:1 }
}
</style>
