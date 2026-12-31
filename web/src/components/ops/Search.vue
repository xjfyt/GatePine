<script setup lang="ts">
import { Search, RefreshCw } from 'lucide-vue-next'
defineProps<{ placeholder: string; loading?: boolean; busy?: boolean }>()
const query = defineModel<string>({ required: true })
defineEmits<{ refresh: [] }>()
</script>
<template>
  <div class="ops-tools">
    <div class="op-search">
      <Search :size="15" />
      <input type="search" :placeholder="placeholder" :aria-label="placeholder" v-model="query" />
    </div>
    <slot name="filters" />
    <button type="button" class="op-icon" title="刷新" aria-label="刷新" :disabled="loading || busy" @click="$emit('refresh')">
      <RefreshCw :size="15" :class="{ 'op-spin': loading }"/>
    </button>
    <slot />
  </div>
</template>
