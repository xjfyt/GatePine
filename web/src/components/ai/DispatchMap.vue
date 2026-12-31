<script setup lang="ts">
import { computed, ref } from 'vue'
import { ChevronRight, GitBranch, Timer } from 'lucide-vue-next'
import type { AiTarget, AiTargetMetrics } from '../../types'
import { scheduledAliases, schedule, taskLabels, quotaStatus, type Task } from './targets'

const props = defineProps<{
  targets:AiTarget[]
  stats:Map<string,AiTargetMetrics>
  published:Map<string,AiTarget>
}>()
defineEmits<{inspect:[target:AiTarget]}>()
const aliasId = ref('')
const task = ref<Task>('chat')
const aliases = computed(() => scheduledAliases(props.targets))
const alias = computed(() => aliases.value.find(a => a.id === aliasId.value) ??
  aliases.value.find(a => a.members.length > 1) ?? aliases.value[0])
const operation = computed(() => alias.value?.tasks.includes(task.value) ? task.value : alias.value?.tasks[0])
const tiers = computed(() => !alias.value ? [] : schedule(alias.value.members,operation.value).map(tier => ({
  priority:tier.priority,
  entries:tier.entries.map(entry => ({...entry,info:feedback(entry.target)})),
})))
function feedback(t:AiTarget) {
  const m = props.stats.get(t.id)
  const status = quotaStatus(props.published.get(t.id) ?? t,m)
  if (status) return {text:status,busy:!!m && status !== '缺少窗口指标'}
  return {text:(m?.windowRequests ?? 0).toLocaleString('zh-CN') + ' 次 / 窗口',busy:false}
}
function shareLabel(percent:number) {
  return percent < 0.1 ? '<0.1%' : percent > 99.9 && percent < 100 ? '>99.9%' :
    percent.toLocaleString('zh-CN',{maximumFractionDigits:1})+'%'
}
</script>

<template>
  <section v-if="alias" class="panel dispatch-map" aria-label="别名调度">
    <div class="heading">
      <h2><GitBranch :size="16"/>别名调度</h2>
      <select :value="alias.id" aria-label="调度别名与路由" @change="aliasId=($event.target as HTMLSelectElement).value">
        <option v-for="a in aliases" :key="a.id" :value="a.id">{{ a.name }} · {{ a.route }}</option>
      </select>
      <div class="tasks" role="group" aria-label="调度任务">
        <button v-for="kind in alias.tasks" :key="kind" :aria-pressed="operation === kind"
          @click="task=kind">{{ taskLabels[kind] }}</button>
      </div>
    </div>
    <div class="timeline">
      <div v-for="(tier,index) in tiers" :key="tier.priority" class="tier" :class="{reserve:index>0}">
        <h3>{{ index ? '备用' : '首选' }}<span>优先级 {{ tier.priority }}</span></h3>
        <div class="nodes">
          <button v-for="{target,share,info} in tier.entries" :key="target.id" class="node"
            :aria-label="'检查部署 ' + target.id" @click="$emit('inspect',target)">
            <span class="id" :title="target.id">{{ target.id }}</span>
            <span class="bar" aria-hidden="true"><i :style="{width:share+'%'}"/></span>
            <b>{{ shareLabel(share) }}</b>
            <span class="state" :class="{busy:info.busy}">
              <Timer v-if="info.busy" :size="13"/>{{ info.text }}
            </span>
            <ChevronRight :size="14"/>
          </button>
        </div>
      </div>
    </div>
    <p>百分比表示同级的配置权重。实际分流还取决于来源规则、剩余额度和冷却状态。点击部署可查看配额。</p>
  </section>
</template>

<style scoped>
.dispatch-map { padding:16px 20px;min-width:0 }
.heading,.tasks,h2,h3,.state { display:flex;align-items:center;gap:9px }
h2 { font-size:16px;flex-shrink:0 }
h2 svg { color:var(--blue) }
select { min-width:0;max-width:300px;height:32px;font-size:13px;margin-left:auto;text-overflow:ellipsis }
.tasks { padding:3px;gap:2px;background:#f0f4fa;border-radius:9px }
.tasks button { white-space:nowrap;padding:4px 11px;border-radius:6px;color:var(--muted);font-size:12px;font-weight:550 }
.tasks button[aria-pressed=true] { color:var(--blue);background:white;box-shadow:0 1px 4px #1833691a }
.timeline { margin:12px 0 9px;max-height:242px;overflow:auto;overscroll-behavior:contain }
.tier { display:grid;align-items:start;grid-template-columns:148px minmax(0,1fr);position:relative;--ink:#2665d7;--bar:#387cff }
.reserve { --ink:#1e7285;--bar:#22acb2 }
.tier:not(:last-child)::before { content:"";position:absolute;left:6px;top:20px;height:100%;border-left:1px dashed #c7d7ee }
h3 { position:relative;color:var(--ink);font-size:13px;height:36px }
h3::before { content:"";width:13px;height:13px;background:var(--bar);border:3px solid white;border-radius:50%;box-shadow:0 0 0 1px #d9e4f3 }
h3 span,p,.node .state { font-weight:400;color:var(--muted);font-size:12px }
.tier + .tier { padding-top:4px }
.nodes { min-width:0 }
.node { display:grid;width:100%;padding:7px 5px 7px 12px;border-radius:7px;grid-template-columns:minmax(90px,1fr) minmax(70px,1.25fr) 56px 137px 15px;gap:10px;font-size:13px;text-align:left }
.node:hover { background:var(--hover);color:var(--blue) }
.node:focus-visible { outline-offset:-2px }
.node .id { white-space:nowrap;overflow:hidden;text-overflow:ellipsis;font-weight:550 }
.node svg { color:#7390b4 }
.bar { height:6px;background:#eff3f9;border-radius:5px;overflow:hidden }
.bar i { display:block;background:var(--bar);height:100%;border-radius:inherit;min-width:1px }
.node b { text-align:right;color:var(--ink);font-weight:600 }
.state { justify-content:flex-end;gap:5px }
.state.busy,.state.busy svg { color:#a45c13 }
@container (max-width:760px) {
  .dispatch-map { padding:14px }
  .heading { flex-wrap:wrap }
  .heading select { flex:1;max-width:none;min-width:120px }
  .tasks { width:100% }
  .tasks button { flex:1 }
  .tier { display:block }
  .tier:not(:last-child)::before { display:none }
  h3 { height:32px }
  .node { grid-template-columns:minmax(0,1fr) auto 14px;gap:4px 8px;padding:7px 3px }
  .node .bar { grid-row:2;grid-column:1 }
  .node .state { grid-row:1;grid-column:2 }
  .node b { grid-row:2;grid-column:2;font-size:12px }
  .node > svg { grid-column:3;grid-row:1/3 }
}
</style>
