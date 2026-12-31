<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, reactive, ref, watch } from 'vue'
import { CircleAlert, FileClock, KeyRound, ScrollText, ShieldCheck, SlidersHorizontal, UsersRound } from 'lucide-vue-next'
import type { Context } from '../../types'
import Search from './Search.vue'
import AuditPager from './AuditPager.vue'
import { dateTime } from './shared'
import { actionLabels, auditReader, emptyFilter, sources, type AuditPage, type Category, type Move } from './AuditPage'

const { ctx, identities } = defineProps<{ctx:Context; identities?:boolean}>()
const filters = reactive(emptyFilter(identities))
const expanded = ref(false)
const top = ref<HTMLElement>()
const groups = [
  {id:'',label:'全部记录',icon:ScrollText},
  {id:'config',label:'配置发布',icon:FileClock},
  {id:'certificate',label:'证书导入',icon:ShieldCheck},
  {id:'user',label:'账号与登录',icon:UsersRound},
  {id:'key',label:'访问密钥',icon:KeyRound},
  {id:'denied',label:'登录失败',icon:CircleAlert},
] as const
const categories = computed(()=>groups.filter(g=>!g.id || !filters.source || sources[g.id]===filters.source))
const actions = computed(()=>actionLabels(filters))
const details = computed(()=>[!identities && filters.source, filters.actor.trim(), filters.from, filters.until].filter(Boolean).length)
const narrowed = computed(()=>!!(filters.q || filters.category || filters.action || details.value || filters.limit!==20))
const { page, loading, failed, refresh, move, cancel } = auditReader(path=>ctx.api<AuditPage>(path))
const position = computed(()=>({
  number:page.value?.number ?? 1, count:page.value?.items.length ?? 0, loading:loading.value,
  previous:page.value?.previous.length ?? 0, more:!!page.value?.nextCursor,
}))
function category(id: Category | '') {
  filters.category = filters.category===id ? '' : id
  filters.action = ''
}
watch(()=>filters.source,()=>{
  if (!categories.value.some(group=>group.id===filters.category)) filters.category = ''
  if (!actions.value.has(filters.action)) filters.action = ''
},{flush:'sync'})
function clear() {
  Object.assign(filters,emptyFilter(identities))
}
function byActor(actor:string) {
  filters.actor = actor
  expanded.value = true
  top.value?.scrollIntoView({block:'nearest'})
}
async function turn(direction:Move) {
  await move(direction)
  await nextTick()
  top.value?.scrollIntoView({block:'nearest'})
}

watch(()=>[ctx.username,ctx.role,identities],clear)
watch(()=>({...filters,owner:ctx.username,role:ctx.role}), (current,prior)=>{
  const typing = prior && (current.q!==prior.q || current.actor!==prior.actor)
  void refresh(filters,typing ? 260 : 0)
},{immediate:true})
onBeforeUnmount(cancel)
</script>

<template>
  <div :class="identities ? 'identity-audit' : 'ops-card'" class="audit-panel">
    <div ref="top" class="categories" role="group" aria-label="审计分类">
      <button v-for="g in categories" :key="g.id" type="button" :aria-pressed="g.id===filters.category" @click="category(g.id)">
        <component :is="g.icon" :size="15"/>{{ g.label }}
      </button>
    </div>
    <Search v-model="filters.q" placeholder="搜索操作者、动作代码或详情" :loading="loading" @refresh="refresh(filters)">
      <template #filters>
        <select aria-label="筛选动作" v-model="filters.action">
          <option value="">所有动作</option>
          <option v-for="[code,label] in actions" :key="code" :value="code">{{ label }}</option>
        </select>
        <button type="button" class="op-btn more" aria-label="更多筛选" :aria-expanded="expanded" @click="expanded=!expanded">
          <SlidersHorizontal :size="15"/>更多筛选<span v-if="details">{{ details }}</span>
        </button>
      </template>
      <button v-if="narrowed" type="button" class="reset" @click="clear">重置筛选</button>
    </Search>
    <div v-if="expanded" class="advanced">
      <label v-if="!identities">事件来源
        <select v-model="filters.source" aria-label="事件来源">
          <option value="">全部来源</option><option value="config">配置事件</option><option value="identity">身份事件</option>
        </select>
      </label>
      <label>操作者<input v-model="filters.actor" aria-label="操作者" maxlength="512" autocomplete="off" placeholder="完整名称" /></label>
      <label>起始时间（含）<input type="datetime-local" v-model="filters.from" aria-label="起始时间（含）" /></label>
      <label>结束时间（不含）<input type="datetime-local" v-model="filters.until" aria-label="结束时间（不含）" /></label>
      <label>每页条数<select v-model.number="filters.limit" aria-label="每页条数">
        <option v-for="count in [20,50,100]" :key="count" :value="count">{{ count }} 条</option>
      </select></label>
      <p class="ops-tip">按浏览器本地时区查询。操作者需完整匹配，关键词按片段匹配。</p>
    </div>
    <p v-if="failed" class="ops-failure" role="alert">{{ failed }}
      <button v-if="!page && !loading" type="button" class="reset" @click="refresh(filters)">重新查询</button>
    </p>
    <template v-if="page?.items.length">
      <AuditPager top v-bind="position" @move="turn"/>
      <div class="ops-scroll op-mobile-list" :aria-busy="loading">
        <table>
          <thead><tr><th>操作时间</th><th>操作者</th><th>动作</th><th>详情</th></tr></thead>
          <tbody>
            <tr v-for="row in page.items" :key="row.id">
              <td class="op-mono"><time :datetime="row.createdAt" :title="row.createdAt">{{ dateTime(row.createdAt) }}</time>
                <span class="origin">{{ row.source==='config' ? '配置事件' : '身份事件' }}</span>
              </td>
              <td><button type="button" class="actor" :title="'筛选操作者 '+row.actor" @click="byActor(row.actor)">
                <span aria-hidden="true" class="op-avatar">{{ row.actor[0]?.toUpperCase() }}</span>{{ row.actor }}
              </button></td>
              <td>
                <span class="op-tag" :class="{warn:/denied|disable|remove|revoke|unbind/.test(row.action)}">{{ actions.get(row.action) || row.action }}</span>
                <span v-if="actions.has(row.action)" class="ops-tip op-mono">{{ row.action }}</span>
              </td>
              <td class="op-wrap">{{ row.detail || '—' }}</td>
            </tr>
          </tbody>
        </table>
      </div>
      <AuditPager v-if="page.items.length>=10" v-bind="position" @move="turn"/>
    </template>
    <div v-else-if="!failed" class="ops-empty" role="status">
      <ScrollText/>
      <strong>{{ loading ? '正在加载记录' : narrowed ? '没有匹配的操作' : '暂无操作记录' }}</strong>
      <span v-if="!loading">{{ narrowed ? '请调整条件或重置筛选。' : identities ? '成员、登录和访问密钥管理操作将显示在这里。' : '配置发布和身份管理等操作会记录在此处。' }}</span>
    </div>
  </div>
  <p class="ops-tip" :class="{inset:identities}">
    <template v-if="position.number>1 && !position.previous">已到回看边界，可返回本次查询首页继续查看。</template>
    时间按浏览器本地时区显示。翻页时保留本次查询范围，刷新可查看新记录。
  </p>
</template>

<style scoped>
.inset {padding:13px 18px;border-top:1px solid var(--subline)}
.categories {display:flex;flex-wrap:wrap;gap:5px;padding:14px 20px 0;scroll-margin-top:80px}
.categories button,.reset {font-size:13px;line-height:1.5;gap:7px;padding:7px 10px;border-radius:8px;color:var(--muted)}
.categories button:hover,.reset:hover {background:var(--hover);color:var(--navy)}
.categories [aria-pressed=true],.more[aria-expanded=true] {background:var(--soft);color:var(--blue);font-weight:600}
.reset {color:var(--blue)}
.more span {border-radius:6px;padding:0 5px;font-size:11px;background:var(--blue);color:white}
.advanced {display:grid;grid-template-columns:minmax(112px,1fr) minmax(140px,1fr) repeat(2,minmax(215px,1.25fr)) auto;gap:10px;padding:0 20px 14px}
.identity-audit .advanced {grid-template-columns:minmax(140px,1fr) repeat(2,minmax(215px,1.25fr)) auto}
.advanced label {display:grid;gap:6px;min-width:0;font-size:13px;font-weight:550}
.advanced .ops-tip {grid-column:1/-1}
.identity-audit .ops-failure {padding:0 18px 14px}
td .ops-tip {margin-top:3px;font-size:11px}
.actor {text-align:left;white-space:normal;overflow-wrap:anywhere;max-width:220px;font-weight:550}
.actor:hover {color:var(--blue)}
.actor .op-avatar {width:29px;height:29px;font-size:12px;margin-right:2px}
.origin {display:block;margin-top:3px;font:11px/1.5 system-ui,sans-serif;color:var(--muted)}
.ops-scroll td:last-child {font-size:13px;color:#435876}
@container ops (max-width:900px) {
  .audit-panel .advanced {grid-template-columns:repeat(2,minmax(0,1fr))}
}
@container ops (max-width:760px) {
  .categories {padding:12px 12px 0;gap:4px}
  .categories button {font-size:12px;padding:6px 7px}
  .advanced {padding-inline:13px}
  .ops-scroll td:first-child {grid-column:1/3;grid-row:3;color:var(--muted);display:flex;align-items:center;gap:8px;flex-wrap:wrap}
  .origin {margin:0}
  .ops-scroll td:nth-child(2) {grid-column:1;grid-row:1}
  .ops-scroll td:nth-child(3) {grid-column:2;grid-row:1;text-align:right}
  .ops-scroll td:nth-child(4) {grid-column:1/3;grid-row:2}
  .ops-scroll .ops-tip {display:none}
  .actor {max-width:100%}
}
@container ops (max-width:540px) {
  .audit-panel .advanced {grid-template-columns:minmax(0,1fr)}
  .advanced input[type=datetime-local] {max-width:100%;min-width:0}
  .categories {display:grid;grid-template-columns:repeat(2,minmax(0,1fr))}
  .categories button {justify-content:start}
  .more {padding:0 8px;font-size:12px}
}
</style>
