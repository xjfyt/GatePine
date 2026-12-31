<script setup lang="ts">
import { computed, nextTick, ref } from 'vue'
import { GitMerge, Plus, Trash2 } from 'lucide-vue-next'
import type { Aggregate, Service } from '../../types'
import { blankSource } from './Aggregate'

const props = defineProps<{ services: Service[] }>()
const value = defineModel<Aggregate>({ required:true })
const timeout = computed({
  get: () => value.value.timeoutMs ?? 1000,
  set: (ms: number) => { value.value.timeoutMs = ms },
})
const choices = computed(() => props.services.filter(s =>
  ['http','https'].includes(s.protocol) && s.aggregatePaths?.length && !s.preserveHost && s.hostHeader === undefined))
const paths = computed(() => new Map(choices.value.map(s => [s.id,s.aggregatePaths!])))
const required = computed(() => value.value.sources.filter(s => s.required !== false).length)
const area = ref<HTMLElement>()
async function changeCount(remove?: number) {
  const sources = value.value.sources
  if (remove === undefined) sources.push(blankSource())
  else sources.splice(remove,1)
  await nextTick()
  const index = Math.min(remove ?? sources.length, sources.length - 1)
  area.value?.querySelectorAll<HTMLInputElement>('.source-name')[index]?.focus()
}
</script>

<template>
  <section ref="area" class="aggregate" aria-label="聚合源">
    <div class="budget">
      <div>
        <h3 class="net-subtitle"><GitMerge :size="16" aria-hidden="true"/>并行读取</h3>
        <p class="net-note">授权、读取和组装共用 50 至 5000 毫秒。</p>
      </div>
      <label>聚合总超时（毫秒）
        <input v-model.number="timeout" type="number" min="50" max="5000" required>
      </label>
    </div>
    <p class="net-note" id="aggregate-guide">选择 2 至 4 个源。名称用作返回数据的字段名，以小写字母开头，可含数字和下划线，最多 32 位。</p>
    <p v-if="!choices.length" class="net-error" role="status">请先在 HTTP 或 HTTPS 上游服务中设置「聚合读取许可」。</p>
    <div v-for="(source,i) in value.sources" :key="i" class="source" role="group" :aria-label="'源 '+(i+1)">
      <div class="source-head">
        <b>源 {{ i + 1 }}</b>
        <label class="net-check">
          <input type="checkbox" :aria-label="'源 '+(i+1)+' 必需'" :checked="source.required !== false"
            @change="source.required = ($event.target as HTMLInputElement).checked">
          必需
        </label>
        <button type="button" class="net-icon net-red" :disabled="value.sources.length <= 2"
          :aria-label="'删除源 '+(i+1)" @click="changeCount(i)">
          <Trash2 :size="15" aria-hidden="true"/>
        </button>
      </div>
      <div class="fields">
        <label>名称
          <input v-model.trim="source.name" class="source-name" :aria-label="'源 '+(i+1)+' 名称'" required
            :placeholder="i === 0 ? 'catalog' : i === 1 ? 'notice' : '字段名'" aria-describedby="aggregate-guide"
            spellcheck="false" autocapitalize="off" autocomplete="off">
        </label>
        <label>服务
          <select v-model="source.serviceId" :aria-label="'源 '+(i+1)+' 服务'" required @change="source.path=''">
            <option value="" disabled>选择服务</option>
            <option v-if="source.serviceId && !paths.has(source.serviceId)" :value="source.serviceId" disabled>
              {{ source.serviceId }} · 已失效
            </option>
            <option v-for="s in choices" :key="s.id" :value="s.id">{{ s.id }}{{ s.note ? ' · '+s.note : '' }}</option>
          </select>
        </label>
        <label>许可路径
          <select v-model="source.path" :aria-label="'源 '+(i+1)+' 路径'" required :disabled="!paths.has(source.serviceId)">
            <option value="" disabled>{{ source.serviceId ? '选择路径' : '请先选择服务' }}</option>
            <option v-if="source.path && !paths.get(source.serviceId)?.includes(source.path)" :value="source.path" disabled>
              {{ source.path }} · 未获许可
            </option>
            <option v-for="path in paths.get(source.serviceId)" :key="path" :value="path">{{ path }}</option>
          </select>
        </label>
      </div>
      <p v-if="source.serviceId && !paths.has(source.serviceId)" class="net-error">原服务不可用，请重新选择已授权的服务。</p>
      <p v-else-if="source.path && !paths.get(source.serviceId)?.includes(source.path)" class="net-error">原路径未获许可，请重新选择。</p>
    </div>
    <div class="add">
      <button type="button" class="btn small" :disabled="value.sources.length >= 4" @click="changeCount()">
        <Plus :size="14" aria-hidden="true"/>添加源
      </button>
      <span aria-live="polite">{{ value.sources.length }} / 4 个源 · {{ required }} 个必需</span>
    </div>
    <p v-if="!required" class="net-error" role="alert">请至少将一个源设为必需。</p>
    <p v-else class="net-note">任一必需源失败时，整次请求失败。只有可选源失败时，仍返回 200 和其余数据，complete 为 false。</p>
  </section>
</template>

<style scoped>
.aggregate,.source,.fields{display:grid;min-width:0;grid-template-columns:minmax(0,1fr);gap:10px}
.budget,.source-head,.add{display:flex;gap:8px;align-items:center;flex-wrap:wrap}
.budget,.add{justify-content:space-between}
.budget .net-note{margin-top:4px}
.budget label{flex:0 1 152px}
.source{gap:6px;padding:8px 12px 13px;border:1px solid #dce6fa;border-radius:11px;background:linear-gradient(115deg,#f5f9ff,#fbfdff)}
.source-head b{border-radius:6px;background:#e4eeff;color:var(--net-accent);padding:2px 8px;font-size:12px;font-weight:600}
.source-head .net-check{margin-left:auto;min-height:30px;font-weight:500}
.source-head .net-check:has(:checked){color:var(--net-accent)}
.fields{grid-template-columns:minmax(0,.8fr) minmax(0,1fr) minmax(0,1fr)}
.fields select:disabled{background-color:#f6f8fc;color:var(--net-muted);cursor:not-allowed}
.add span,.aggregate .net-note{color:var(--net-muted);font-size:12px}
.add span{font-variant-numeric:tabular-nums}
@media(max-width:560px){
  .fields{grid-template-columns:minmax(0,1fr)}
  .budget label{flex:1 1 100%}
  .source-head .net-check,.add button{min-height:36px}
}
</style>
