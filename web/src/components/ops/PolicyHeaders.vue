<script setup lang="ts">
import { computed, nextTick, ref } from 'vue'
import { Minus, Plus, X } from 'lucide-vue-next'
import type { HeaderRow } from './PolicyRules'

const props = defineProps<{ label: string; readOnly: boolean; rows: HeaderRow[] }>()
const list = ref<HTMLElement>()
const deletes = computed(() => props.rows.filter(row => row.mode === 'remove').length)
const writes = computed(() => props.rows.length - deletes.value)

async function add(mode: HeaderRow['mode']) {
  if (props.readOnly || (mode === 'set' ? writes.value : deletes.value) >= 32) return
  props.rows.push({mode, name:'', value:''})
  await nextTick()
  list.value?.querySelector<HTMLInputElement>('.ph-row:last-child input')?.focus()
}
</script>

<template>
  <section ref="list" class="ph-list" :aria-label="label + '改写'">
    <div class="ph-head">
      <strong>{{ label }}<span v-if="rows.length" class="ph-count">设置 {{ writes }} · 删除 {{ deletes }}</span></strong>
      <div v-if="!readOnly" class="op-actions">
        <button type="button" class="op-btn compact" :aria-label="'设置' + label" :disabled="writes >= 32"
          @click="add('set')"><Plus :size="14" />设置</button>
        <button type="button" class="op-btn compact" :aria-label="'删除' + label" :disabled="deletes >= 32"
          @click="add('remove')"><Minus :size="14" />删除</button>
      </div>
      <span v-if="!rows.length && readOnly" class="ops-tip">保持原样</span>
    </div>
    <div v-for="(row, index) in rows" :key="index" class="ph-row" :class="{ locked:readOnly, remove:row.mode === 'remove' }">
      <span class="ph-mode">{{ row.mode === 'remove' ? '删除' : '设置' }}</span>
      <input v-model.trim="row.name" :aria-label="label + '名称 ' + (index+1)" autocomplete="off"
        :readonly="readOnly" :placeholder="row.mode === 'remove' ? 'X-Debug' : 'X-Region'" maxlength="128" :spellcheck="false">
      <input v-if="row.mode === 'set'" v-model="row.value" :aria-label="label + '值 ' + (index+1)" autocomplete="off"
        :readonly="readOnly" placeholder="cn-east" :spellcheck="false">
      <button v-if="!readOnly" type="button" class="op-icon danger" :aria-label="'移除' + label + '规则 ' + (index+1)"
        @click="props.rows.splice(index, 1)"><X :size="15" /></button>
    </div>
  </section>
</template>

<style scoped>
.ph-list { display:grid; gap:9px; min-width:0; padding:13px; border:1px solid var(--line); border-radius:11px }
.ph-count { margin-left:10px; color:var(--muted); font-size:12px; font-weight:400 }
.ph-head .op-btn:first-child { color:var(--blue); background:var(--hover) }
.ph-head .op-btn:hover { background:var(--soft) }
.ph-head { display:flex; align-items:center; justify-content:space-between; flex-wrap:wrap; gap:6px; font-size:13px }
.ph-row { display:grid; grid-template-columns:auto minmax(0,1fr) minmax(0,1.3fr) auto; gap:8px; align-items:center }
.ph-row.locked { grid-template-columns:auto minmax(0,1fr) minmax(0,1.3fr) }
.ph-mode { font-size:12px;color:var(--blue);padding:4px 7px;border-radius:6px;background:var(--soft) }
.ph-row.remove .ph-mode {color:#93501a;background:#fff4e6}
.ph-row.remove input {grid-column:2 / 4}
.ph-row input { min-width:0; font:13px/1.5 ui-monospace,SFMono-Regular,Consolas,monospace }
@media(max-width:520px) {
  .ph-list { padding:10px }
  .ph-row { grid-template-columns:auto minmax(0,1fr) auto; gap:6px; padding-top:10px; border-top:1px solid var(--subline) }
  .ph-row.locked { grid-template-columns:auto minmax(0,1fr) }
  .ph-row input,.ph-row.remove input { grid-column:2 }
  .ph-row button { grid-column:3; grid-row:1 }
  .ph-count { display:block; margin:2px 0 0; font-size:11px }
}
</style>
