<script setup lang="ts">
import { Plus, X } from 'lucide-vue-next'

const props = defineProps<{ label: string; readOnly: boolean; rows: { name: string; value: string }[] }>()
</script>

<template>
  <div class="ph-list">
    <div class="ph-head">
      <strong>{{ label }}</strong>
      <button v-if="!readOnly" type="button" class="op-btn compact"
        @click="props.rows.push({ name: '', value: '' })"><Plus :size="14" />添加</button>
    </div>
    <span v-if="!rows.length" class="ops-tip">保持原样</span>
    <div v-for="(row, index) in rows" :key="index" class="ph-row">
      <input v-model.trim="row.name" :aria-label="label + '名称 ' + (index+1)" autocomplete="off"
        :readonly="readOnly" placeholder="X-Region" :spellcheck="false">
      <input v-model="row.value" :aria-label="label + '值 ' + (index+1)" autocomplete="off"
        :readonly="readOnly" placeholder="cn-east" :spellcheck="false">
      <button v-if="!readOnly" type="button" class="op-icon" :aria-label="'删除' + label + ' ' + (index+1)"
        @click="props.rows.splice(index, 1)"><X :size="15" /></button>
    </div>
  </div>
</template>

<style scoped>
.ph-list { display: grid; gap: 8px; min-width: 0 }
.ph-head { display:flex; align-items:center; justify-content:space-between; font-size:13px }
.ph-row { display:grid; grid-template-columns: minmax(0,1fr) minmax(0,1.4fr) auto; gap:8px; align-items:center }
.ph-row input { min-width: 0 }
</style>
