<script setup lang="ts">
import { ref } from 'vue'
import { Search, RefreshCw, X } from 'lucide-vue-next'
defineProps<{ placeholder:string; loading?:boolean; busy?:boolean; local?:boolean }>()
const query = defineModel<string>({ required:true })
defineEmits<{ refresh: [] }>()
const input = ref<HTMLInputElement>()
function clear() {query.value=''; input.value?.focus()}
</script>
<template>
  <div class="ops-tools">
    <div class="op-search">
      <Search :size="16"/>
      <input type="search" ref="input" :placeholder="placeholder" :aria-label="placeholder" v-model="query" />
      <button v-if="query" type="button" aria-label="清除关键词" @click="clear"><X :size="14"/></button>
    </div>
    <slot name="filters" />
    <button v-if="!local" type="button" class="op-icon" title="刷新" aria-label="刷新" :disabled="loading || busy" @click="$emit('refresh')">
      <RefreshCw :size="15" :class="{ 'op-spin': loading }"/>
    </button>
    <slot />
  </div>
</template>
