<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { Check, ChevronLeft, ChevronRight } from 'lucide-vue-next'
import { fieldLabel } from '../ops/ReleaseDiff'
import type { Change, Choice } from './merge'

const props = defineProps<{items:Change[]; choices?:ReadonlyMap<string,Choice>;disabled?:boolean}>()
const emit = defineEmits<{choose:[item:Change,side:Choice]}>()
const labels = {draft:'草案',live:'线上',both:'双方一致',conflict:'冲突'}
const sides = ['draft','live'] as const
const page = ref(1)
const pages = computed(()=>Math.max(Math.ceil(props.items.length/8),1))
watch(pages,n=>{page.value=Math.min(n,page.value)})
const visible = computed(()=>props.items.slice((page.value-1)*8,page.value*8))
const display = (v:unknown) => v===undefined?'无此项':JSON.stringify(v,null,2)
function describe(item:Change) {
  if (item.field) return fieldLabel(item.field)
  if (!item.base) return '新增资源'
  return item.side==='conflict'?'删除与修改':'删除资源'
}
</script>

<template>
  <div class="rows">
    <article v-for="row in visible" :key="row.key" :aria-label="row.resource+' · '+describe(row)">
      <div class="line">
        <b>{{ row.resource }}</b><span>{{ describe(row) }}</span>
        <small v-if="row.side!=='conflict'">{{ labels[row.side] }}</small>
        <small v-else-if="choices?.has(row.key)" class="done"><Check :size="13"/>已选择</small>
        <small v-else class="todo">待选择</small>
      </div>
      <div v-if="row.side==='conflict'" class="options">
        <button v-for="side in sides" :key="side" type="button" :aria-pressed="choices?.get(row.key)===side"
          :disabled="disabled" @click="emit('choose',row,side)">
          <span>采用{{ labels[side] }}<Check v-if="choices?.get(row.key)===side" :size="14"/></span>
          <code>{{ row[side]===undefined ? (row.field?'移除此字段':'删除资源') : display(row[side]) }}</code>
        </button>
      </div>
      <details>
        <summary>{{ row.side==='conflict'?'查看基线':'查看变化' }}</summary>
        <p>基线</p><pre tabindex="0">{{ display(row.base) }}</pre>
        <template v-if="row.side!=='conflict'">
          <p>{{ labels[row.side] }}</p><pre tabindex="0">{{ display(row.side==='live'?row.live:row.draft) }}</pre>
        </template>
      </details>
    </article>
    <div v-if="pages>1" class="pager">
      <button type="button" class="icon-btn" aria-label="上一页" :disabled="page===1" @click="page--"><ChevronLeft :size="15"/></button>
      <span aria-live="polite">{{ page }} / {{ pages }}</span>
      <button type="button" class="icon-btn" aria-label="下一页" :disabled="page>=pages" @click="page++"><ChevronRight :size="15"/></button>
    </div>
  </div>
</template>

<style scoped>
.rows{border:1px solid var(--line);border-radius:12px;overflow:hidden}
article{padding:12px 14px;overflow-wrap:anywhere}
article+article,.pager{border-top:1px solid var(--subline)}
.line,.pager,.line small,.options button>span{display:flex;align-items:center;gap:6px}
.line{flex-wrap:wrap;color:var(--muted);gap:6px 12px}
.line b{font-weight:600;color:var(--text)}
.line small{margin-left:auto;font-size:12px}
.done{color:#037661}
.todo{color:#965b00}
.options{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:10px;margin:10px 0}
.options button{border-radius:10px;border:1px solid var(--line);padding:10px 12px;text-align:left;display:flex;flex-direction:column;gap:7px;min-width:0}
.options button:hover{background:var(--hover)}
.options button>span{font-size:12px;color:var(--muted);font-weight:550}
.options button[aria-pressed=true]{border-color:var(--blue);background:var(--soft);box-shadow:inset 0 0 0 1px var(--blue)}
.options button[aria-pressed=true]>span{color:var(--blue)}
pre,code{display:block;white-space:pre-wrap;overflow-wrap:anywhere;word-break:break-word;font-size:12px;max-height:130px;max-width:100%;overflow:auto;line-height:1.55}
pre{margin:3px 0;background:var(--hover);padding:8px 10px;border-radius:7px}
details{font-size:12px;margin-top:4px}
summary{color:var(--blue);cursor:pointer;width:fit-content}
p{color:var(--muted);margin-top:8px}
.pager{justify-content:flex-end;color:var(--muted);padding:4px 9px;font-size:12px}
@media(max-width:520px){.options{grid-template-columns:minmax(0,1fr);gap:7px}article{padding:10px}}
</style>
