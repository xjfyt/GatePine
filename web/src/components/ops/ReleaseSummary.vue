<script setup lang="ts">
import { computed, ref } from 'vue'
import { ArrowRight, ChevronDown, FileJson2 } from 'lucide-vue-next'
import type { Config } from '../../types'
import { compareConfigs, fieldLabel } from './ReleaseDiff'
import { matches } from './shared'

const props = defineProps<{ base:Config; snapshot:Config; current:number; version:number; dirty:boolean }>()
const groups = computed(()=>compareConfigs(props.base,props.snapshot))
const differences = computed(()=>groups.value.some(row=>row.reordered || row.items.length!==row.counts.same))
const states = {added:'新增',modified:'变更',removed:'移除',same:'相同'}
const query=ref('')
const changedOnly=ref(false)
const expanded=ref<Record<string,number>>({})
const json=ref(false)
const shown=computed(()=>groups.value.map(group=>({
  ...group,
  rows:group.items.filter(item=>(!changedOnly.value || item.change!=='same') &&
    matches(query.value,item.id,item.note || '',group.label,...(item.fields ?? []).flatMap(key=>[key,fieldLabel(key)]))),
})).filter(group=>group.rows.length || (group.reordered && changedOnly.value && !query.value)))
</script>
<template>
  <section class="comparison" aria-label="版本差异">
    <header>
      <h3>{{ dirty?'当前草案':'生效 v'+current }} <ArrowRight :size="14"/> 所选 v{{ version }}</h3>
      <label v-if="differences" class="op-check"><input type="checkbox" v-model="changedOnly">只看差异</label>
    </header>
    <p class="ops-tip">{{ differences?'以当前'+(dirty?'草案':'配置')+'为基准，列出所选版本的资源变化。':'资源与当前'+(dirty?'草案':'配置')+'一致。' }}</p>
    <input v-if="groups.length" type="search" v-model="query" aria-label="在版本中搜索" placeholder="查找资源标识、类型、备注或变更字段">
    <div v-for="group in shown" :key="group.key" class="group">
      <strong>{{ group.label }} · {{ group.total }}</strong>
      <span v-if="group.reordered" class="op-tag warn">顺序有变</span>
      <div v-for="row in group.rows.slice(0,expanded[group.key] ?? 8)" :key="row.id" class="resource">
        <span :class="row.change">
          <code>{{ row.id }}</code><small v-if="row.note">{{ row.note }}</small>
          <small v-if="row.fields" class="fields">变更字段 · {{ row.fields.map(fieldLabel).join('、') }}</small>
        </span>
        <small v-if="row.change!=='same'" :class="['op-tag',row.change]">{{ states[row.change] }}</small>
      </div>
      <button type="button" v-if="group.rows.length>(expanded[group.key] ?? 8)"
        @click="expanded[group.key]=(expanded[group.key] ?? 8)+40">
        继续显示 · 还有 {{ group.rows.length-(expanded[group.key] ?? 8) }} 项<ChevronDown :size="14"/>
      </button>
    </div>
    <p v-if="!shown.length" class="ops-tip">{{ query?'没有匹配的资源':'此版本没有资源' }}</p>
  </section>
  <details @toggle="json=($event.target as HTMLDetailsElement).open">
    <summary><FileJson2 :size="15"/>完整配置<ChevronDown :size="15"/></summary>
    <pre v-if="json">{{ JSON.stringify(snapshot,null,2) }}</pre>
  </details>
</template>
<style scoped>
.comparison {display:grid;gap:10px;min-width:0}
header,h3,.resource,summary {display:flex;align-items:center;gap:8px;flex-wrap:wrap}
header,.resource {justify-content:space-between}
header + p {margin-top:-5px}
h3 {font-size:14px}
.group {padding:12px 14px;border:1px solid var(--line);border-radius:10px;background:linear-gradient(180deg,#f7faff,#fff 54px);min-width:0}
.group strong {display:inline-block;margin:0 8px 4px 0;font-size:13px}
.resource {padding:5px 0;font-size:12px}
.resource + .resource {border-top:1px solid var(--subline)}
.resource span {min-width:0;flex:1;overflow-wrap:anywhere}
.resource span small {display:block;font-size:12px;color:var(--muted)}
.resource .op-tag {font-size:11px}
.op-tag.added {color:#077866;background:#e4f8f3}
.op-tag.modified {color:var(--blue);background:var(--soft)}
.op-tag.removed {color:var(--danger);background:#fff1f1}
span.removed {color:var(--muted)}
button {font-size:12px;color:var(--blue);padding:6px 0}
details {min-width:0}
summary {cursor:pointer;color:var(--blue);font-size:13px;list-style:none}
summary::-webkit-details-marker {display:none}
details[open] summary svg:last-child {transform:rotate(180deg)}
pre {max-height:42vh;overflow:auto;padding:14px;background:var(--bg);border-radius:8px;font-size:12px;white-space:pre-wrap;overflow-wrap:anywhere;user-select:text}
</style>
