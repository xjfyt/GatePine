<script setup lang="ts">
import { computed, ref } from 'vue'
import { Check, Copy } from 'lucide-vue-next'
import type { AiTarget, AiTargetMetrics, Config } from '../../types'
import { aiApiPath } from '../net/resources'
import { protocols, providerOrigin, routeOrigin, basePaths, tasks, taskLabel, operations, quotaRows, sameLimits, capabilityLabel } from './targets'
import { coverage, refusals } from './diagnostics'
import { percent } from '../overview/display'

const props = defineProps<{target:AiTarget;config:Config;stats?:AiTargetMetrics;published?:AiTarget}>()
const service = computed(() => props.config.services.find(s => s.id === props.target.serviceId))
const route = computed(() => props.config.routes.find(r => r.id === props.target.routeId))
const rows = computed(() => quotaRows((props.stats && props.published) || props.target,props.stats))
const quotaEdited = computed(() => props.published && !sameLimits(props.target,props.published))
const limits = computed(() => refusals(props.stats))
const usage = computed(() => props.stats && coverage([props.stats]))
const paths = computed(() => {
  const r = route.value
  if (!r) return []
  const allows = (method:string) => !r.methods.length || r.methods.includes(method)
  const paths = []
  if (allows('GET')) paths.push('GET ' + aiApiPath(r.pathPrefix,'models'))
  if (allows('POST')) {
    for (const kind of tasks(props.target)) paths.push('POST ' + aiApiPath(r.pathPrefix,operations[kind]))
  }
  return paths
})
const status = ref('')
async function copy() {
  try {
    await navigator.clipboard.writeText(props.target.alias)
    status.value = '已复制别名'
  } catch { status.value = '请手动复制别名' }
}
const n = (value:number) => value.toLocaleString('zh-CN')
</script>

<template>
  <div class="ai-body detail">
    <div class="model">
      <strong>{{ target.alias }}</strong>
      <button class="icon-btn" aria-label="复制别名" title="复制别名" @click="copy">
        <Check v-if="status==='已复制别名'" :size="15"/><Copy v-else :size="15"/>
      </button>
      <small role="status">{{ status }}</small>
    </div>
    <p>部署 {{ target.id }} · {{ protocols[target.provider] }} · {{ target.model }}</p>
    <dl>
      <dt>任务类型</dt><dd>{{ taskLabel(target) }}</dd>
      <dt>模型能力</dt><dd>{{ capabilityLabel(target) }}</dd>
      <dt>上游服务</dt><dd>{{ target.serviceId }} {{ service?.note }}</dd>
      <dt>基础路径</dt><dd>{{ target.basePath || basePaths[target.provider] }}</dd>
      <dt>流量分配</dt><dd>优先级 {{ target.priority }} · 权重 {{ target.weight || 1 }}</dd>
      <template v-if="stats">
        <dt>上游调用</dt><dd>请求 {{ n(stats.requests) }} · 错误 {{ n(stats.errors) }} · 受限 {{ n(stats.limited) }} · 在途 {{ n(stats.active) }}</dd>
        <dt>Token 用量</dt>
        <dd v-if="stats.usageSamples">输入 {{ n(stats.inputTokens) }} · 输出 {{ n(stats.outputTokens) }} · {{ n(stats.usageSamples) }} 次回报</dd>
        <dd v-else>暂无用量回报</dd>
        <template v-if="usage">
          <dt>用量覆盖</dt>
          <dd>{{ percent(usage.known,usage.total) }} · 已结束 {{ n(usage.total) }} · 未知 {{ n(usage.unknown) }}
            <p v-if="stats.usageMissing">成功请求中有 {{ n(stats.usageMissing) }} 次缺少完整用量。</p>
            <p v-if="stats.usageLate">有 {{ n(stats.usageLate) }} 次用量在原窗口结束后回报。</p>
          </dd>
        </template>
        <template v-if="stats.cancelled"><dt>调用取消</dt><dd>{{ n(stats.cancelled) }} 次</dd></template>
      </template>
    </dl>
    <section class="quota" aria-label="部署配额">
      <div class="quota-top">
        <h3>{{ stats ? '当前配额' : '配置限额' }}</h3>
        <span v-if="stats?.cooldownSeconds" class="pause">冷却 {{ stats.cooldownSeconds }} 秒</span>
        <span v-if="stats?.windowRemainingSeconds">窗口剩余 {{ stats.windowRemainingSeconds }} 秒</span>
        <span v-else-if="stats?.windowRemainingSeconds===0">等待下一次请求</span>
        <span v-else>等待窗口指标</span>
      </div>
      <div v-for="q in rows" :key="q.label" class="quota-row" :class="{full:q.full}">
        <span>{{ q.label }}</span>
        <span class="meter" aria-hidden="true" :class="{unset:q.percent===undefined}">
          <i v-if="q.percent!==undefined" :style="{width:Math.min(100,q.percent)+'%'}"/>
        </span>
        <span class="usage"><b>{{ q.used == null ? '—' : n(q.used) }}</b> / {{ q.limit ? n(q.limit) : '不限' }}</span>
      </div>
      <p v-if="quotaEdited && stats">上方为已发布的限额。草案并发 {{ target.maxConcurrency || 32 }}，每分钟请求 {{ target.rpm ? n(target.rpm) : '不限' }}，Token {{ target.tpm ? n(target.tpm) : '不限' }}。</p>
      <p v-if="stats?.quotaLimited">累计达到分钟限额 {{ n(stats.quotaLimited) }} 次。</p>
      <p v-if="stats?.windowExcessTokens" class="pause">当前窗口已超出软限 {{ n(stats.windowExcessTokens) }} Token。</p>
      <p>分钟窗口为 60 秒。Token 按已回报的输入与输出合计，可能超过软限。</p>
    </section>
    <section v-if="limits.length" aria-label="部署未选中原因">
      <h3>部署未选中原因</h3>
      <div class="limits">
        <span v-for="item in limits" :key="item.label">{{ item.label }} <b>{{ n(item.count) }}</b></span>
      </div>
      <p>按部署累计，跳过当前部署后，同一请求仍可能成功切换到其他部署。</p>
    </section>
    <template v-if="route">
      <h3>调用方式</h3>
      <p>{{ route.id }} · {{ routeOrigin(config,route) || route.host }} · 监听器 {{ route.listenerId }}</p>
      <pre>{{ paths.join('\n') }}</pre>
      <p>使用路由策略的调用密钥，通过 Bearer 或 X-API-Key 认证，二选一。模型名填写当前调用方获准使用的别名。</p>
      <p v-if="paths.some(path => path.endsWith('/embeddings'))">调用向量接口前，请确认上游模型支持向量化。</p>
      <template v-if="target.task==='responses'">
        <p>Responses 使用无状态输入。请在 input 中直接提供内容，按上方的声明选择能力。</p>
        <p v-if="target.capabilities?.includes('tools')">
          每轮最多一次函数调用。应用须等到 completed 终态，再校验参数、检查授权并去重后执行。回传时重新提供函数定义，用 call_id 配对调用和结果。
        </p>
        <p v-else>当前部署未声明函数调用能力。</p>
        <p v-if="target.capabilities?.some(k => k === 'jsonObject' || k === 'jsonSchema')">
          通过 text.format 指定已声明的 JSON 格式。实际支持情况请用该模型和账号验证。
        </p>
        <p v-else>当前部署未声明结构化输出能力。</p>
      </template>
      <p v-if="Object.keys(route.headers).length">此路由还要求指定的请求头，请核对路由规则。</p>
    </template>
    <template v-if="target.keyEnv && service">
      <h3>网关环境变量</h3>
      <p>配置供应商密钥 {{ target.keyEnv }} 后，须同时指定来源。</p>
      <pre>{{ target.keyEnv }}_ORIGIN={{ providerOrigin(service) }}</pre>
    </template>
  </div>
</template>

<style scoped>
.detail { font-size:13px;overflow-wrap:anywhere }
.model { display:flex;align-items:center;gap:8px;flex-wrap:wrap }
.model strong { font-size:20px }
.model small { color:var(--blue);font-size:12px }
p,dt { color:var(--muted);line-height:1.7 }
dl { display:grid;grid-template-columns:74px minmax(0,1fr);gap:10px 8px;margin:18px 0 }
dd { margin:0 }
pre { padding:12px 14px;background:var(--hover);color:var(--navy);font-size:12px;line-height:1.9;border-radius:8px;white-space:pre-wrap }
h3 { margin:18px 0 7px;padding-top:16px;border-top:1px solid var(--subline);font-size:14px }
.quota { padding:14px 16px;background:var(--hover);border-radius:10px }
.quota-top { display:flex;align-items:center;gap:6px;flex-wrap:wrap }
.quota-top h3 { margin:0 auto 0 0;padding:0;border:0 }
.quota-top span,.quota p { font-size:12px;color:var(--muted) }
.quota p { margin-top:10px }
.quota-row { display:grid;grid-template-columns:76px minmax(36px,1fr) minmax(115px,auto);align-items:center;gap:12px;margin-top:10px;font-size:12px }
.usage { text-align:right }
.meter { height:6px;border-radius:4px;overflow:hidden;background:#e2eaf7 }
.meter.unset { background:repeating-linear-gradient(-45deg,#dfe8f7 0 3px,#f0f5fb 3px 5px) }
.meter i { display:block;height:100%;border-radius:inherit;background:#3376f4 }
.full i { background:#db893a }
.quota .pause,.full b { color:#a45505 }
.limits { display:flex;flex-wrap:wrap;gap:6px;margin:10px 0 }
.limits span { padding:5px 9px;background:#fff6e6;color:#89510c;font-size:12px;border-radius:7px }
@media(max-width:480px) {
  .quota { padding:12px }
  .quota-row { grid-template-columns:76px minmax(0,1fr);gap:5px }
  .meter { grid-column:1/-1;grid-row:2 }
}
</style>
