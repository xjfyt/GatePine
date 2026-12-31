<script setup lang="ts">
import { actions, displayTarget, outcomes, sources, type Simulation } from './samples'
import { affinityLabel } from '../net/affinity'
import SourceList from '../net/SourceList.vue'
defineProps<{ result:Simulation, compare?:boolean }>()
</script>

<template>
  <div class="decision">
    <template v-if="compare">
      <b>{{ result.routeId || '未匹配路由' }}</b>
      <p v-if="result.routeId">
        {{ actions[result.action] || result.action }} {{ result.redirectCode || '' }}
        <code v-if="!result.canaryPercent && !result.aggregate">{{ displayTarget(result) }}</code>
      </p>
      <p v-if="result.action === 'redirect'" class="source">{{ result.redirectKeepQuery ? '保留原查询参数' : '固定目标' }}</p>
      <p v-if="result.path && result.action!=='redirect'">{{ result.aggregate ? '入口路径' : '最终路径' }} <code>{{ result.path }}</code></p>
    </template>
    <p v-if="result.peerSource || result.policyIds?.length" class="source">
      {{ sources[result.peerSource] }}
      <template v-if="result.policyIds?.length"> · 策略 {{ result.policyIds.join(' → ') }}</template>
    </p>
    <div v-if="result.affinity" class="affinity">
      <strong>{{ affinityLabel(result.affinity, !!result.canaryServiceId) }}</strong>
      <p v-if="result.affinity.source === 'consumer'">在线认证后按调用方选择节点，试算不读取凭据。</p>
      <p v-else-if="result.affinity.candidateServiceId">候选服务 <code>{{ result.affinity.candidateServiceId }}</code> · 请核对该分支的检查结果。</p>
      <p v-else-if="result.canaryServiceId">未确定候选服务。请核对样例 IP、转发链和主服务访问规则。</p>
      <p v-if="result.affinity.sticky && result.affinity.source !== 'consumer'">节点由在线健康状态和权重决定。</p>
    </div>
    <SourceList v-if="result.aggregate" :value="result.aggregate"/>
    <div v-for="(branch,i) in result.branches" :key="i" class="branch"
      :class="{ candidate:branch.serviceId === result.affinity?.candidateServiceId && !!branch.serviceId }">
      <div class="status">
        <span v-if="result.aggregate">父请求</span>
        <span v-else-if="result.branches.length>1">{{ i?'灰度':'主服务' }} {{ branch.serviceId }} · {{ branch.percent }}%</span>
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
.affinity,.candidate{padding:7px 10px;background:#fff;border-radius:7px;border:1px solid #d6e3fc}
.affinity strong{color:var(--navy)}
.affinity p{color:#50617d}
.candidate{border-left:3px solid var(--blue)}
.source,.branch p{color:#50617d}
.branch p.online{color:#84500d}
.status{display:flex;align-items:center;gap:5px;flex-wrap:wrap;font-weight:550}
.status>.badge{padding:0 7px}
summary{cursor:pointer;color:var(--blue)}
</style>
