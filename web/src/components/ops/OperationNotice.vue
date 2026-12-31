<script setup lang="ts">
import { Clock3 } from 'lucide-vue-next'
import type { Verification } from './Operation'
defineProps<{ check:Verification }>()
</script>

<template>
  <aside role="status">
    <Clock3 :size="16" aria-hidden="true"/>
    <div>{{ check.message }}<small>操作标识 <code>{{ check.recheck.id }}</code></small></div>
  </aside>
</template>

<style scoped>
aside { display:flex;align-items:flex-start;gap:8px;border-radius:9px;padding:11px 13px;color:#865207;background:#fff7e9;font-size:13px;line-height:1.55 }
svg { margin-top:2px;flex-shrink:0 }
small { display:block;margin-top:4px;font-size:12px }
code { overflow-wrap:anywhere;user-select:all }
</style>
