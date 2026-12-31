<script setup lang="ts">
import { computed, watch } from 'vue'
import { ChevronLeft, ChevronRight } from 'lucide-vue-next'
import { pageSize } from './shared'
const props = defineProps<{ count: number }>()
const page = defineModel<number>({required:true})
const pages = computed(() => Math.max(1, Math.ceil(props.count / pageSize)))
watch(pages, count => { page.value = Math.min(page.value, count) })
</script>
<template>
  <div v-if="pages > 1" class="op-pager">
    <span>共 {{ count }} 条</span>
    <button type="button" class="op-icon" aria-label="上一页" :disabled="page < 2" @click="page--"><ChevronLeft :size="15"/></button>
    <span>{{ page }} / {{ pages }}</span>
    <button type="button" class="op-icon" aria-label="下一页" :disabled="page >= pages" @click="page++"><ChevronRight :size="15"/></button>
  </div>
</template>
<style scoped>
.op-pager {display:flex; align-items:center; justify-content:flex-end; gap:8px; padding:8px 14px; color:var(--muted); font-size:12px; border-top:1px solid var(--line)}
.op-pager>span:first-child {margin-right:auto}
</style>
