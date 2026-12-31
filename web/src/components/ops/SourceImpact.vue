<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import type { Config } from '../../types'
import { aggregateImpact } from './ReleaseDiff'
import SourceList from '../net/SourceList.vue'

const props = defineProps<{ base:Config; next:Config }>()
const rows = computed(() => aggregateImpact(props.base, props.next))
const limit = 10
const start = ref(0)
watch(rows, () => start.value = 0)
</script>

<template>
  <div v-if="rows.length" class="impact" role="region" aria-label="聚合路由影响">
    <b>聚合路由影响 · {{ rows.length }} 条</b>
    <div v-for="row in rows.slice(start,start+limit)" :key="row.id" class="affected">
      <strong>{{ row.id }}</strong> · {{ row.action }}
      <p v-if="row.refs.length">{{ row.refs.join('、') }}</p>
      <details>
        <summary>查看来源与路径</summary>
        <template v-if="row.before">
          <b>变更前</b><SourceList :value="row.before"/>
        </template>
        <template v-if="row.after">
          <b>变更后</b><SourceList :value="row.after"/>
        </template>
      </details>
    </div>
    <div v-if="rows.length>limit" class="pages">
      <button type="button" :disabled="!start" @click="start-=limit">上一页</button>
      {{ start+1 }}–{{ Math.min(start+limit,rows.length) }}
      <button type="button" :disabled="start+limit>=rows.length" @click="start+=limit">下一页</button>
    </div>
  </div>
</template>

<style scoped>
.impact { min-width:0;border:1px solid #d6e3fb;background:var(--hover);padding:10px 14px;border-radius:10px;font-size:12px;line-height:1.65;overflow-wrap:anywhere }
.impact>b { font-size:13px;color:var(--navy) }
.affected { padding-top:6px }
.affected+.affected,.pages { margin-top:6px;border-top:1px solid var(--line) }
p { color:var(--muted) }
summary,button { cursor:pointer;color:var(--blue);min-height:24px }
.pages { display:flex;gap:12px;align-items:center;justify-content:flex-end;flex-wrap:wrap;padding-top:6px }
button:disabled { color:var(--muted);cursor:default }
</style>
