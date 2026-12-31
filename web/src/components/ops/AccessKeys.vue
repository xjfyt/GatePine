<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import {
  ArrowUpRight, Bot, Braces, CircleOff, CodeXml, KeyRound, Plus, RotateCw,
  CalendarClock, KeySquare, SearchX, Sparkles, Terminal, TriangleAlert, Watch,
} from 'lucide-vue-next'
import type { Context } from '../../types'
import AccessKeyDialog from './AccessKeyDialog.vue'
import { purposes, scopeName, type AccessKey, type Purpose, type Task } from './AccessKeyModel'
import Pager from './Pager.vue'
import Search from './Search.vue'
import FilterTabs from './FilterTabs.vue'
import { dateTime, matches, roles, useList, usePage } from './shared'

const { ctx } = defineProps<{ ctx: Context }>()
const { list, loading, failed, refresh } = useList<AccessKey>(ctx,'/tokens')
const now = ref(Date.now())
watch(list, () => { now.value = Date.now() }, {flush:'sync'})
const clock = window.setInterval(() => { now.value = Date.now() }, 30000)
onBeforeUnmount(() => clearInterval(clock))
const icons = { mcp:Bot, skill:Sparkles, automation:Terminal }
const task = ref<Task>()
const kind = ref<Purpose|''>('')
const query = ref('')
const state = ref('')
const { page, visible } = usePage(query,kind,state)
const daysLeft = (item:AccessKey) => Math.ceil((Date.parse(item.expiresAt) - now.value) / 86400000)
const active = computed(() => list.value.filter(item => daysLeft(item) > 0))
const filters = computed(()=>[
  {id:'',label:'当前有效',icon:KeySquare,count:active.value.length},
  {id:'expiring',label:'7 天内到期',icon:CalendarClock,attention:true,count:active.value.filter(item=>daysLeft(item)<=7).length},
  {id:'unused',label:'暂无使用记录',icon:Watch,count:active.value.filter(item=>!item.lastUsedAt).length},
])
function remaining(item:AccessKey) {
  const end=Date.parse(item.expiresAt)
  const lifetime=end-Date.parse(item.createdAt)
  return lifetime>0 ? Math.min(100,Math.max(0,100*(end-now.value)/lifetime)) : 0
}
const filtered = computed(() => !!(query.value.trim() || kind.value || state.value))
const results = computed(() => active.value.filter(item =>
  (!kind.value || item.kind===kind.value) &&
  (state.value === 'expiring' ? daysLeft(item) <= 7 : state.value === 'unused' ? !item.lastUsedAt : true) &&
  matches(query.value,item.name,item.id,item.owner,roles[item.role],purposes[item.kind],...item.scopes,...item.scopes.map(scopeName))
))
function clearFilters() {
  query.value = kind.value = state.value = ''
  page.value = 1
}
function changed() {
  if (task.value?.action === 'new') clearFilters()
  void refresh()
}
</script>
<template>
  <div class="ops-stack access">
    <section class="ops-card intro">
      <div class="mark"><KeyRound :size="23" /></div>
      <div>
        <h2>管理 API <span>Bearer</span></h2>
        <p>为 MCP、Skill 和自动化任务分别授权。业务 API Key 请前往
          <button class="link" @click="ctx.navigate('policies')">访问策略<ArrowUpRight :size="13"/></button>
        </p>
      </div>
      <div class="actions">
        <button class="op-btn" @click="task={action:'help'}"><CodeXml :size="16"/>调用示例</button>
        <button class="op-btn primary" @click="task={action:'new'}"><Plus :size="16"/>新建密钥</button>
      </div>
    </section>
    <section class="ops-card" aria-label="访问密钥列表">
      <FilterTabs v-if="active.length" v-model="state" label="密钥状态" :items="filters"/>
      <Search v-model="query" placeholder="搜索名称、ID、创建人或权限" :loading="loading" @refresh="refresh">
        <template #filters>
          <select v-model="kind" aria-label="筛选用途">
            <option value="">全部用途</option>
            <option v-for="(label,id) in purposes" :key="id" :value="id">{{ label }}</option>
          </select>
        </template>
        <button v-if="filtered && results.length" class="op-btn" @click="clearFilters">清除筛选</button>
      </Search>
      <div v-if="failed" class="ops-empty" role="alert">
        <TriangleAlert/><strong>无法加载密钥</strong><span>{{ failed }}</span>
        <button class="op-btn" @click="refresh">重新加载</button>
      </div>
      <div v-else-if="loading && !list.length" class="ops-empty" role="status">正在读取访问密钥…</div>
      <div v-else-if="!results.length" class="ops-empty">
        <template v-if="filtered">
          <SearchX/><strong>没有符合条件的密钥</strong>
          <button class="op-btn" @click="clearFilters">清除筛选</button>
        </template>
        <template v-else>
          <div class="empty-keys" aria-hidden="true"><Braces/><KeyRound/><Terminal/></div>
          <strong>还没有可用的访问密钥</strong>
          <p>为每个调用方创建独立密钥，按需选择权限和有效期。<br>创建后可在这里查看使用情况、轮换或撤销密钥。</p>
        </template>
      </div>
      <template v-else>
        <div class="ops-scroll">
          <table>
            <thead><tr><th>密钥名称 / 用途</th><th>授权范围</th><th>最近使用</th><th>到期时间</th><th>操作</th></tr></thead>
            <tbody>
              <tr v-for="item in visible(results)" :key="item.id">
                <td>
                  <div class="key-name">
                    <span class="badge" :class="item.kind"><component :is="icons[item.kind]" :size="17"/></span>
                    <div>
                      <button class="key-title" title="查看密钥详情" @click="task={action:'details',key:item}">{{ item.name }}</button>
                      <p class="ops-tip">{{ purposes[item.kind] }} · {{ item.owner }}</p>
                    </div>
                  </div>
                </td>
                <td data-label="授权范围">
                  <div>
                    {{ roles[item.role] }}
                    <p class="ops-tip">{{ scopeName(item.scopes[0]) }}{{ item.scopes.length>1?' 等 '+item.scopes.length+' 项':'' }}</p>
                  </div>
                </td>
                <td data-label="最近使用">
                  <div>{{ item.lastUsedAt ? dateTime(item.lastUsedAt) : '暂无记录' }}
                    <p class="ops-tip">认证成功 {{ item.useCount.toLocaleString() }} 次</p>
                  </div>
                </td>
                <td data-label="到期时间">
                  <div :title="dateTime(item.expiresAt)">{{ dateTime(item.expiresAt,true) }}
                    <p class="ops-tip lifetime" :class="{soon:daysLeft(item)<=7}">
                      <span class="meter" aria-hidden="true"><i :style="{width:remaining(item)+'%'}"/></span>
                      {{ daysLeft(item)===1 ? '24 小时内到期' : '剩余 '+daysLeft(item)+' 天' }}
                    </p>
                  </div>
                </td>
                <td>
                  <div class="op-actions">
                    <button class="link" @click="task={action:'details',key:item}">详情</button>
                    <button class="link" @click="task={action:'rotate',key:item}"><RotateCw :size="14"/>轮换</button>
                    <button class="link danger" @click="task={action:'revoke',key:item}"><CircleOff :size="14"/>撤销</button>
                  </div>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <Pager v-model="page" :count="results.length"/>
      </template>
    </section>
    <AccessKeyDialog v-if="task" :ctx="ctx" :task="task" @close="task=undefined" @changed="changed"/>
  </div>
</template>
<style scoped>
.access {container-type:inline-size}
.intro {display:flex;align-items:center;gap:14px;padding:22px;background:linear-gradient(110deg,#f4f8ff,#fff 68%)}
.mark,.key-name .badge {display:grid;place-items:center;flex:none;color:var(--blue);background:#edf3ff}
.mark {height:44px;width:44px;border-radius:13px;color:white;background:linear-gradient(150deg,#5390ff,#1d54c9);box-shadow:inset 0 1px 2px #ffffff7a,0 4px 11px #2359ce24}
.intro h2 {display:flex;align-items:center;gap:8px;font-size:15px}
.intro h2 span {font:11px/1.6 ui-monospace,monospace;border:1px solid #dbe7ff;border-radius:5px;padding:0 6px;color:var(--blue);background:var(--soft)}
.intro p {margin-top:4px;font-size:13px;color:var(--muted)}
.link {display:inline-flex;gap:3px;color:var(--blue);font-size:13px}
.link:hover {text-decoration:underline;text-underline-offset:3px}
.link.danger {color:var(--danger)}
.actions {display:flex;gap:9px;margin-left:auto}
.empty-keys {display:flex;align-items:center;justify-content:center;height:76px;margin-bottom:6px}
.empty-keys svg {width:45px;height:45px;padding:10px;color:#89a6d5;border:1px solid #dae5f8;background:var(--hover);border-radius:13px;transform:rotate(-13deg)}
.empty-keys svg:last-child {transform:rotate(13deg)}
.empty-keys svg:nth-child(2) {width:60px;height:60px;padding:15px;z-index:1;margin:0 -9px;transform:translateY(-6px);background:linear-gradient(150deg,#4d86ff,#1c4ab9);color:white;box-shadow:0 6px 15px #2156d329;border:0;border-radius:17px}
.ops-empty p {line-height:1.9}
.key-name {display:flex;align-items:center;gap:11px;white-space:normal;overflow-wrap:anywhere}
.key-title {display:block;text-align:left;font-weight:600;overflow-wrap:anywhere}
.key-title:hover {color:var(--blue)}
.key-name .badge {height:35px;width:35px;border-radius:10px}
.badge.skill {color:#6744ca;background:#f2efff}
.badge.automation {background:#eef2f8;color:#506385}
td:first-child {max-width:280px;min-width:145px}
td:last-child {width:1px}
th:last-child {text-align:center}
.lifetime {display:flex;align-items:center;gap:6px}
.lifetime.soon {color:#99570a}
.meter {width:36px;height:4px;background:#e7edf6;border-radius:4px}
.meter i {display:block;height:100%;min-width:2px;background:#5486e7;border-radius:4px}
.soon .meter i {background:#df9932}
.op-actions {gap:4px;justify-content:flex-end}
.op-actions .link {min-height:32px;padding:0 7px;border-radius:7px}
.op-actions .link:hover {background:var(--soft);text-decoration:none}
.op-actions .link.danger:hover {background:#fff2f2}
@container (max-width:880px) {
  .intro {align-items:flex-start;display:grid;gap:10px 14px;grid-template-columns:auto 1fr}
  .actions {grid-column:2;margin-left:0}
  .ops-scroll table,.ops-scroll tbody {display:block}
  .ops-scroll thead {display:none}
  .ops-scroll tr {display:grid;grid-template-columns:repeat(3,1fr);gap:12px;padding:15px}
  .ops-scroll td {padding:0;display:block;min-width:0;white-space:normal;font-size:13px}
  .ops-scroll td:first-child,.ops-scroll td:last-child {grid-column:1/-1;width:auto;max-width:none;padding:0}
  .ops-scroll td[data-label]::before {content:attr(data-label);display:block;font-size:12px;color:var(--muted);margin-bottom:4px}
  .op-actions {border-top:1px solid var(--subline);padding-top:6px;gap:23px}
}
@container (max-width:520px) {
  .intro {padding:15px}
  .actions {grid-column:1/-1;gap:8px}
  .actions .op-btn {flex:1;padding-inline:8px}
  .ops-scroll tr {grid-template-columns:minmax(0,1fr)}
  .ops-scroll td[data-label] {display:flex;justify-content:space-between;gap:12px;text-align:right}
  .ops-scroll td[data-label]::before {flex-shrink:0}
  .lifetime {justify-content:flex-end}
  .op-actions {gap:10px}
  .ops-empty {padding:45px 12px}
}
</style>
