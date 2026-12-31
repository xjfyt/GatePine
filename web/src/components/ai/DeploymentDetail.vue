<script setup lang="ts">
import { computed, ref } from 'vue'
import { Check, Copy } from 'lucide-vue-next'
import type { AiTarget, AiTargetMetrics, Config } from '../../types'
import { aiApiPath } from '../net/resources'
import { protocols, providerOrigin, routeOrigin, basePaths } from './targets'

const props = defineProps<{target:AiTarget;config:Config;stats?:AiTargetMetrics}>()
const service = computed(() => props.config.services.find(s => s.id === props.target.serviceId))
const route = computed(() => props.config.routes.find(r => r.id === props.target.routeId))
const paths = computed(() => {
  const r = route.value
  if (!r) return []
  const allows = (method:string) => !r.methods.length || r.methods.includes(method)
  const paths = []
  if (allows('GET')) paths.push('GET ' + aiApiPath(r.pathPrefix,'models'))
  if (allows('POST')) {
    paths.push('POST ' + aiApiPath(r.pathPrefix))
    if (props.target.provider === 'openai') paths.push('POST ' + aiApiPath(r.pathPrefix,'embeddings'))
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
      <dt>上游服务</dt><dd>{{ target.serviceId }} {{ service?.note }}</dd>
      <dt>基础路径</dt><dd>{{ target.basePath || basePaths[target.provider] }}</dd>
      <dt>流量分配</dt><dd>优先级 {{ target.priority }} · 权重 {{ target.weight || 1 }}</dd>
      <dt>请求限制</dt><dd>并发 {{ target.maxConcurrency || 32 }} · {{ target.rpm ? n(target.rpm) + ' 次 / 分钟' : '每分钟不限' }}</dd>
      <template v-if="stats">
        <dt>上游调用</dt><dd>请求 {{ n(stats.requests) }} · 错误 {{ n(stats.errors) }} · 受限 {{ n(stats.limited) }} · 在途 {{ n(stats.active) }}</dd>
        <dt>Token 用量</dt>
        <dd v-if="stats.usageSamples">输入 {{ n(stats.inputTokens) }} · 输出 {{ n(stats.outputTokens) }} · {{ n(stats.usageSamples) }} 次回报</dd>
        <dd v-else>暂无用量回报</dd>
      </template>
    </dl>
    <template v-if="route">
      <h3>调用方式</h3>
      <p>{{ route.id }} · {{ routeOrigin(config,route) || route.host }} · 监听器 {{ route.listenerId }}</p>
      <pre>{{ paths.join('\n') }}</pre>
      <p>使用路由策略的调用密钥，通过 Bearer 或 X-API-Key 认证，二选一。模型名填写别名。</p>
      <p v-if="paths.some(path => path.endsWith('/embeddings'))">调用向量接口前，请确认上游模型支持向量化。</p>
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
</style>
