<script setup lang="ts">
import { computed, ref } from 'vue'
import { ScrollText } from 'lucide-vue-next'
import Pager from './Pager.vue'
import type { Context } from '../../types'
import Search from './Search.vue'
import { usePage, dateTime, matches, useList } from './shared'

type Entry = { actor: string; action: string; detail: string; createdAt: string }
const { ctx } = defineProps<{ctx:Context}>()
const { list, loading, failed, refresh } = useList<Entry>(ctx,'/audit')
const query = ref('')
const action = ref('')
const actions = computed(() => Array.from(new Set(list.value.map(row => row.action))).sort())
const filtered = computed(() => list.value.filter(row =>
  (!action.value || row.action===action.value) && matches(query.value, row.actor, row.action, row.detail)))
const { page, visible } = usePage(query, action)
</script>
<template>
  <div class="ops-card">
    <Search v-model="query" placeholder="搜索操作者、动作或详情" :loading="loading" @refresh="refresh">
      <template #filters>
        <select aria-label="筛选动作" v-model="action">
          <option value="">所有动作</option>
          <option v-for="value in actions" :key="value">{{ value }}</option>
        </select>
      </template>
    </Search>
    <p v-if="failed" class="ops-failure" role="alert">{{ failed }}</p>
    <div v-if="filtered.length" class="ops-scroll">
      <table>
        <thead><tr><th>操作时间</th><th>操作者</th><th>动作</th><th>详情</th></tr></thead>
        <tbody>
          <tr v-for="(row,i) in visible(filtered)" :key="i">
            <td class="op-mono" :title="row.createdAt">{{ dateTime(row.createdAt) }}</td>
            <td><strong>{{ row.actor }}</strong></td>
            <td><span class="op-tag op-mono">{{ row.action }}</span></td>
            <td class="op-wrap">{{ row.detail || '—' }}</td>
          </tr>
        </tbody>
      </table>
    </div>
    <div v-else-if="!failed" class="ops-empty">
      <ScrollText/>
      <strong>{{ query || action ? '没有匹配的操作' : loading ? '正在加载记录' : '暂无操作记录' }}</strong>
      <button v-if="query || action" class="op-btn" @click="query='';action=''">重置筛选</button>
      <span v-else>配置发布和身份管理等操作会记录在此处。</span>
    </div>
    <Pager v-model="page" :count="filtered.length" />
  </div>
  <p class="ops-tip">显示 {{ filtered.length }} 条记录，共载入 {{ list.length }} 条。时间按浏览器本地时区显示。</p>
</template>
