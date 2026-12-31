<script setup lang="ts">
import type { Component } from 'vue'
defineProps<{
  label:string
  items:{id:string;label:string;count:number;icon:Component;attention?:boolean}[]
}>()
const selected=defineModel<string>({required:true})
</script>
<template>
  <div class="filters" role="group" :aria-label="label" :class="{three:items.length===3, five:items.length===5}">
    <button v-for="item in items" :key="item.id" type="button" :class="{attention:item.attention && item.count}"
      :aria-pressed="selected===item.id" @click="selected=selected===item.id?'':item.id">
      <component :is="item.icon" :size="15"/>
      <span>{{ item.label }}</span>
      <b>{{ item.count.toLocaleString() }}</b>
    </button>
  </div>
</template>
<style scoped>
.filters {display:flex;flex-wrap:wrap;gap:5px;padding:14px 20px 0}
button {font-size:13px;line-height:1.5;gap:7px;padding:6px 9px;border-radius:8px;border:1px solid transparent;color:var(--muted);white-space:nowrap}
button b {min-width:20px;padding:1px 5px;font:600 11px/1.5 -apple-system,system-ui,sans-serif;border-radius:6px;background:#f0f3f9}
button:hover {background:var(--hover);color:var(--navy)}
button[aria-pressed=true] {background:var(--soft);color:var(--blue);font-weight:600}
button[aria-pressed=true] b {background:#fff;box-shadow:0 1px 2px #0c3b8d0a}
button.attention b {background:#fff2df;color:#8f520b}
@container ops (max-width:680px) {
  .filters {gap:4px;padding:12px 12px 0}
  button {padding:6px 7px;gap:5px;font-size:12px}
  button svg {display:none}
}
@container ops (max-width:480px) {
  .filters {display:grid;grid-template-columns:repeat(2,minmax(0,1fr))}
  button {justify-content:space-between}
  .filters.five button:first-child {grid-column:1/-1}
  .filters.three {grid-template-columns:repeat(3,minmax(0,1fr))}
  .three button {flex-direction:column;gap:3px;padding:7px 1px;white-space:normal}
  .filters.three button b {order:-1;font-size:15px;background:none;padding:0;box-shadow:none}
}
</style>
