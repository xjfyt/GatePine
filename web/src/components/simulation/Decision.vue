<script setup lang="ts">
import { actions, outcomes, sources, type Simulation } from './samples'
defineProps<{ result:Simulation, compare?:boolean }>()
</script>

<template>
  <div class="decision">
    <template v-if="compare">
      <b>{{ result.routeId || '未匹配路由' }}</b>
      <p v-if="result.routeId">
        {{ actions[result.action] || result.action }} {{ result.redirectCode || '' }}
        <code v-if="!result.canaryPercent">{{ result.target }}</code>
      </p>
      <p v-if="result.path && result.action!=='redirect'">最终路径 <code>{{ result.path }}</code></p>
    </template>
    <p v-if="result.peerSource || result.policyIds?.length" class="source">
      {{ sources[result.peerSource] }}
      <template v-if="result.policyIds?.length"> · 策略 {{ result.policyIds.join(' → ') }}</template>
    </p>
    <div v-for="(branch,i) in result.branches" :key="i" class="branch">
      <div class="status">
        <span v-if="result.branches.length>1">{{ i?'灰度':'主服务' }} {{ branch.serviceId }} · {{ branch.percent }}%</span>
        <span class="badge" :class="{'bad':branch.outcome==='deny','warn':branch.outcome==='unknown','ok':branch.outcome==='pass'}">
          {{ branch.status || '' }} {{ outcomes[branch.outcome] || branch.outcome }}
        </span>
      </div>
      <p v-for="(reason,j) in branch.reasons" :key="j">{{ reason }}</p>
      <p v-if="branch.onlineChecks?.length" class="online">需在线核验 · {{ branch.onlineChecks.join('、') }}</p>
    </div>
    <details v-if="compare && result.reasons?.length">
      <summary>匹配依据</summary>
      <p v-for="(item,j) in result.reasons" :key="j">{{ item }}</p>
    </details>
  </div>
</template>

<style scoped>
.decision{display:grid;gap:6px;align-content:start;font-size:12px;line-height:1.6;overflow-wrap:anywhere}
b{font-size:13px}
code{color:var(--navy)}
.branch{display:grid;gap:3px}
.source,.branch p{color:#50617d}
.branch p.online{color:#84500d}
.status{display:flex;align-items:center;gap:5px;flex-wrap:wrap;font-weight:550}
.status>.badge{padding:0 7px}
summary{cursor:pointer;color:var(--blue)}
</style>
