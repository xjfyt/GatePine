<script setup lang="ts">
import type { Affinity } from '../../types'

const value = defineModel<Affinity>()
const props = defineProps<{ rollout: boolean, issue: string }>()

function choose(event: Event) {
  const source = (event.target as HTMLSelectElement).value
  if (source === 'consumer') value.value = { source, sticky:true }
  else if (source === 'clientIp') value.value = { source, sticky:!props.rollout || !!value.value?.sticky }
  else value.value = undefined
}
</script>

<template>
  <div class="affinity">
    <div class="fields">
      <label>分组依据
        <select :value="value?.source || ''" @change="choose" aria-describedby="affinity-guide" :aria-invalid="!!issue">
          <option value="">{{ rollout ? '按请求随机' : '默认轮询' }}</option>
          <option value="clientIp">按来源 IP</option>
          <option value="consumer">按已认证调用方</option>
        </select>
      </label>
      <label v-if="value" class="net-check">
        <input type="checkbox" :checked="!!value.sticky" :disabled="value.source === 'consumer'" aria-describedby="affinity-guide"
          @change="value = { source:'clientIp', sticky:($event.target as HTMLInputElement).checked }">
        保持上游节点
      </label>
    </div>
    <div id="affinity-guide" class="guide" aria-live="polite">
      <p v-if="!value" class="net-note">{{ rollout ? '各请求独立分流，服务内按权重轮询。' : '服务内按权重轮询，可按来源或调用方保持节点。' }}</p>
      <p v-else-if="value.source === 'clientIp'" class="net-note">
        {{ rollout ? '按来源 IP 划分版本。共用出口的用户会分到一起，实际请求量占比可能偏离灰度比例。' : '共用出口的用户可能集中到同一节点。' }}
        {{ value.sticky ? '节点故障或维护时可改选。' : rollout ? '服务内仍按权重轮询。' : '' }}
      </p>
      <p v-else class="net-note">按内置策略和业务调用方标识保持节点，轮换密钥不会重新分组。节点故障或维护时可改选。</p>
      <p v-if="issue" class="net-error">{{ issue }}</p>
    </div>
  </div>
</template>

<style scoped>
.affinity,.guide{display:grid;gap:8px;min-width:0}
.affinity{border-top:1px solid var(--net-stroke);padding-top:12px}
.fields{display:flex;align-items:flex-end;gap:8px 18px;flex-wrap:wrap}
.fields label:first-child{flex:1 1 190px}
.fields .net-check{min-height:38px}
.fields .net-check:has(:disabled),.fields .net-check input:disabled{cursor:default}
.guide .net-note{line-height:1.55}
@media(max-width:560px){.fields label:first-child{flex-basis:100%}.fields .net-check{min-height:34px}}
</style>
