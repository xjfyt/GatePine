<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import {
  Activity, ArrowRightLeft, Boxes, BrainCircuit, ChevronLeft, ChevronRight, CircleAlert,
  Coins, Info, Pencil, Plus, Route, Search, Trash2, X,
} from 'lucide-vue-next'
import type { AiTarget, Config, Context, GatewayMetrics } from '../types'
import DispatchMap from '../components/ai/DispatchMap.vue'
import Welcome from '../components/ai/Welcome.vue'
import DeploymentForm from '../components/ai/DeploymentForm.vue'
import DeploymentDetail from '../components/ai/DeploymentDetail.vue'
import Decisions from '../components/ai/Decisions.vue'
import { coverage } from '../components/ai/diagnostics'
import { percent } from '../components/overview/display'
import { aliasCount, protocols, removeDeployment, sameBackend, summarize, taskLabel, taskLabels, tasks, type Task } from '../components/ai/targets'

const props = defineProps<{ctx:Context;metrics:GatewayMetrics|null;published?:Config}>()
const config = computed(() => props.ctx.config)
const allowed = computed(() => props.ctx.role !== 'viewer')
const listener = computed(() => config.value.listeners.some(l => ['http','https'].includes(l.protocol)))
const routes = computed(() => config.value.routes.filter(r => r.action === 'ai'))
const targets = computed(() => config.value.aiTargets ?? [])
const emptyRoute = computed(() => {
  const bound = new Set(targets.value.map(t => t.routeId))
  return routes.value.find(r => !bound.has(r.id))
})
const counters = computed(() => props.metrics?.ai?.targets ?? [])
const stale = computed(() => props.metrics?.revision != null && props.metrics.revision !== props.ctx.revision)
const publishedTargets = computed(() => new Map(props.published?.aiTargets?.map(t => [t.id,t])))
const stats = computed(() => {
  const live = new Map((stale.value ? [] : counters.value).map(c => [c.id,c]))
  if (props.published && props.ctx.dirty) {
    for (const target of targets.value) {
      if (!sameBackend(target,publishedTargets.value.get(target.id))) live.delete(target.id)
    }
  }
  return live
})
const format = (n?:number) => n == null ? '—' : n.toLocaleString('zh-CN')
const summary = computed(() => {
  const total = counters.value.length ? summarize(counters.value) : undefined
  const usage = coverage(counters.value)
  return [
    {label:'模型别名',icon:Boxes,value:format(aliasCount(targets.value)),hint:targets.value.length + ' 个部署'},
    {label:'上游请求',icon:ArrowRightLeft,value:format(total?.requests),hint:total ? '错误 ' + format(total.errors) : '等待指标'},
    {label:'当前在途',icon:Activity,value:format(total?.active),hint:total ? '累计受限 ' + format(total.limited) : '等待指标'},
    {label:'累计 Token',icon:Coins,value:format(total?.usageSamples ? total.tokens : undefined),
      hint:usage ? '覆盖 ' + percent(usage.known,usage.total) + ' · 未知 ' + format(usage.unknown) :
        total?.usageSamples ? format(total.usageSamples) + ' 次用量回报' : '暂无用量回报'},
  ]
})

const search = ref('')
const routeFilter = ref('')
const taskFilter = ref<Task | ''>('')
const page = ref(1)
const size = 15
const filtered = computed(() => {
  const q = search.value.trim().toLowerCase()
  return targets.value.filter(t => (!routeFilter.value || t.routeId === routeFilter.value) &&
    (!taskFilter.value || tasks(t).includes(taskFilter.value)) &&
    (!q || [t.alias,t.id,t.model,t.routeId,t.serviceId,protocols[t.provider],taskLabel(t)].some(x => x.toLowerCase().includes(q))))
})
const pages = computed(() => Math.max(1,Math.ceil(filtered.value.length/size)))
const rows = computed(() => filtered.value.slice((page.value-1)*size,page.value*size)
  .map(t => ({t,m:stats.value.get(t.id)})))
watch([search,routeFilter,taskFilter],() => page.value = 1)
watch(pages,n => page.value = Math.min(n,page.value))
watch(routes,list => { if (!list.some(r => r.id === routeFilter.value)) routeFilter.value = '' })
function reset() { search.value = routeFilter.value = taskFilter.value = ''; page.value = 1 }

const dialog = ref<HTMLDialogElement>()
const selected = ref<AiTarget>()
const mode = ref<'create'|'detail'|'edit'|'remove'>()
const title = computed(() => mode.value && ({create:'新增部署',edit:'编辑部署',detail:'部署详情',remove:'移除部署'})[mode.value])
const last = computed(() => selected.value && targets.value.filter(t => t.routeId === selected.value?.routeId).length === 1)
async function open(view:NonNullable<typeof mode.value>,target?:AiTarget) {
  if (!allowed.value && view !== 'detail') return
  selected.value = target
  mode.value = view
  await nextTick()
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
  dialog.value?.scrollTo(0,0)
}
function close() {
  dialog.value?.close()
  mode.value = undefined
  selected.value = undefined
}
function save(next:Config) {
  if (!allowed.value) return
  if (mode.value === 'create') {
    reset()
    page.value = Math.ceil((next.aiTargets?.length || 1)/size)
  }
  props.ctx.config = next
  close()
  props.ctx.toast('草案已更新，预览发布后生效。','success')
}
</script>

<template>
  <div class="ai-area">
    <Welcome v-if="!targets.length" :allowed="allowed" :listener="listener" :routes="routes.length"
      @navigate="ctx.navigate" @create="open('create')"/>
    <template v-else>
      <div class="ai-summary panel">
        <div v-for="card in summary" :key="card.label">
          <span><component :is="card.icon" :size="15"/>{{ card.label }}</span>
          <b :title="card.value">{{ card.value }}</b>
          <small>{{ card.hint }}</small>
        </div>
      </div>
      <div v-if="stale || emptyRoute || ctx.dirty" class="ai-info" :class="{warn:emptyRoute || stale}">
        <CircleAlert v-if="stale || emptyRoute" :size="16"/><Info v-else :size="16"/>
        <span v-if="stale">汇总来自运行版本 v{{ metrics?.revision }}，当前配置基于 v{{ ctx.revision }}。版本一致后再显示各部署指标。</span>
        <span v-else-if="emptyRoute">路由 {{ emptyRoute.id }} 还没有部署。请添加部署，或在发布前移除空路由。</span>
        <span v-else>列表显示当前草案。请求、在途和用量来自已发布的部署。</span>
      </div>
      <DispatchMap :targets="targets" :stats="stats" :published="publishedTargets" @inspect="open('detail',$event)"/>
      <Decisions v-if="metrics?.ai?.recent?.length" :rows="metrics.ai.recent"/>
      <section class="ai-list panel">
        <div class="ai-tools">
          <h2>模型部署</h2><span class="spacer"/>
          <label><Search :size="16"/><input v-model="search" type="search" placeholder="搜索别名、模型或服务" aria-label="搜索部署"></label>
          <select v-model="taskFilter" aria-label="筛选部署任务">
            <option value="">全部任务</option>
            <option v-for="(label,k) in taskLabels" :key="k" :value="k">{{ label }}</option>
          </select>
          <select v-model="routeFilter" aria-label="筛选 AI 路由">
            <option value="">全部路由</option>
            <option v-for="r in routes" :key="r.id" :value="r.id">{{ r.id }}</option>
          </select>
          <button class="btn" @click="ctx.navigate('routes')"><Route :size="15"/>路由规则</button>
          <button v-if="allowed" class="btn primary" @click="open('create')"><Plus :size="16"/>新增部署</button>
        </div>
        <table v-if="rows.length">
          <thead>
            <tr>
              <th scope="col">模型别名 / 部署</th><th scope="col">协议 / 路由</th>
              <th scope="col">上游模型 / 服务</th><th scope="col">任务 / 分配</th>
              <th scope="col">上游请求</th><th scope="col">操作</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="{t,m} in rows" :key="t.id">
              <td>
                <button class="alias" :title="t.alias" @click="open('detail',t)">{{ t.alias }}</button>
                <small :title="t.id">{{ t.id }}</small>
              </td>
              <td>
                <span class="protocol" :class="t.provider">{{ protocols[t.provider] }}</span>
                <small :title="t.routeId">{{ t.routeId }}</small>
              </td>
              <td data-label="上游"><span :title="t.model">{{ t.model }}</span><small :title="t.serviceId">{{ t.serviceId }}</small></td>
              <td data-label="任务"><span :title="taskLabel(t)">{{ taskLabel(t) }}</span>
                <small :title="'优先级 ' + t.priority + ' · 权重 ' + (t.weight || 1)">P{{ t.priority }} · 权重 {{ t.weight || 1 }}</small></td>
              <td data-label="请求">
                <span :title="format(m?.requests)">{{ format(m?.requests) }}</span>
                <small v-if="m?.cooldownSeconds" class="cooldown">冷却 {{ m.cooldownSeconds }} 秒</small>
                <small v-else-if="m?.quotaLimited" class="cooldown">额度受限 {{ format(m.quotaLimited) }}</small>
                <small v-else-if="m" :class="{errors:m.errors}">错误 {{ format(m.errors) }}</small>
                <small v-else>暂无指标</small>
              </td>
              <td><div class="actions">
                <button class="icon-btn" title="查看部署" aria-label="查看部署" @click="open('detail',t)"><Info :size="16"/></button>
                <button v-if="allowed" class="icon-btn" title="编辑部署" aria-label="编辑部署" @click="open('edit',t)"><Pencil :size="15"/></button>
                <button v-if="allowed" class="icon-btn remove" title="移除部署" aria-label="移除部署" @click="open('remove',t)"><Trash2 :size="15"/></button>
              </div></td>
            </tr>
          </tbody>
        </table>
        <div v-else class="no-match"><Search :size="24"/>没有匹配的部署<button class="btn" @click="reset">清除筛选</button></div>
        <div class="pagination">
          <small>共 {{ filtered.length }} 个部署</small><span class="spacer"/>
          <template v-if="pages > 1">
            <button class="icon-btn" aria-label="上一页" :disabled="page <= 1" @click="page--"><ChevronLeft :size="15"/></button>
            {{ page }} / {{ pages }}
            <button class="icon-btn" aria-label="下一页" :disabled="page >= pages" @click="page++"><ChevronRight :size="15"/></button>
          </template>
        </div>
      </section>
      <p class="footnote">同一路由下，共用别名的部署按优先级和权重分流。上游请求包含切换部署后的尝试，Token 仅统计实际回报的用量。</p>
    </template>
    <dialog ref="dialog" aria-labelledby="ai-title" :class="{compact:mode==='remove'}" @cancel.prevent="close">
      <header>
        <Trash2 v-if="mode==='remove'" class="errors" :size="18"/><BrainCircuit v-else :size="19"/>
        <h2 id="ai-title">{{ title }}</h2><span class="spacer"/>
        <button class="icon-btn" aria-label="关闭" @click="close"><X :size="18"/></button>
      </header>
      <DeploymentForm v-if="allowed && (mode==='create' || mode==='edit')" :config="config"
        :initial="mode==='edit' ? selected : undefined" :route-id="selected?.routeId || emptyRoute?.id || routeFilter"
        :alias="selected?.alias" :initial-task="selected?.task" @save="save" @cancel="close"/>
      <template v-if="mode==='detail' && selected">
        <DeploymentDetail :target="selected" :config="config" :stats="stats.get(selected.id)" :published="publishedTargets.get(selected.id)"/>
        <footer class="ai-footer">
          <button class="btn" @click="close">关闭</button>
          <button v-if="allowed" class="btn" @click="open('create',selected)">添加同名部署</button>
          <button v-if="allowed" class="btn primary" @click="open('edit',selected)">编辑部署</button>
        </footer>
      </template>
      <template v-if="allowed && mode==='remove' && selected">
        <div class="ai-body confirm">
          <p>确认从草案移除 <strong>{{ selected.id }}</strong>？相关路由和上游服务将保留。</p>
          <p v-if="last" class="cooldown">这是路由 {{ selected.routeId }} 的最后一个部署。发布前需补充部署或移除该路由。</p>
        </div>
        <footer class="ai-footer">
          <button class="btn" @click="close">取消</button>
          <button class="btn danger" @click="save(removeDeployment(config,selected.id))">确认移除</button>
        </footer>
      </template>
    </dialog>
  </div>
</template>

<style scoped src="../components/ai/gateway.css"></style>
