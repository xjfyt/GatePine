<script setup lang="ts">
import { Plus, X } from 'lucide-vue-next'

const props = defineProps<{ label: string; readOnly: boolean; rows: { name: string; value: string }[] }>()
</script>

<template>
  <div class="ph-list">
    <div class="ph-head">
      <strong>{{ label }} <span v-if="rows.length" class="ph-count">{{ rows.length }} / 32</span></strong>
      <button v-if="!readOnly" type="button" class="op-btn compact" :disabled="rows.length >= 32"
        :aria-label="'添加' + label"
        @click="props.rows.push({ name: '', value: '' })"><Plus :size="14" />添加</button>
    </div>
    <span v-if="!rows.length" class="ops-tip">保持原样</span>
    <div v-for="(row, index) in rows" :key="index" class="ph-row" :class="{ locked:readOnly }">
      <input v-model.trim="row.name" :aria-label="label + '名称 ' + (index+1)" autocomplete="off"
        :readonly="readOnly" placeholder="X-Region" maxlength="128" :spellcheck="false">
      <input v-model="row.value" :aria-label="label + '值 ' + (index+1)" autocomplete="off"
        :readonly="readOnly" placeholder="cn-east" :spellcheck="false">
      <button v-if="!readOnly" type="button" class="op-icon danger" :aria-label="'删除' + label + ' ' + (index+1)"
        @click="props.rows.splice(index, 1)"><X :size="15" /></button>
    </div>
  </div>
</template>

<style scoped>
.ph-list { display:grid; gap:8px; min-width:0; padding-top:14px; border-top:1px solid var(--subline) }
.ph-count { margin-left:6px; color:var(--muted); font-size:12px; font-weight:400 }
.ph-head .op-btn { color:var(--blue); background:var(--hover) }
.ph-head .op-btn:hover { background:var(--soft) }
.ph-head { display:flex; align-items:center; justify-content:space-between; font-size:13px }
.ph-row { display:grid; grid-template-columns: minmax(0,1fr) minmax(0,1.4fr) auto; gap:8px; align-items:center }
.ph-row.locked { grid-template-columns:minmax(0,1fr) minmax(0,1.4fr) }
.ph-row input { min-width:0; font:13px/1.5 ui-monospace,SFMono-Regular,Consolas,monospace }
@media(max-width:520px) {
  .ph-row { grid-template-columns:minmax(0,1fr) auto; gap:6px; padding:10px; border:1px solid var(--line); border-radius:8px }
  .ph-row.locked { grid-template-columns:minmax(0,1fr) }
  .ph-row button { grid-column:2; grid-row:1 / span 2 }
}
</style>
