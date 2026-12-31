<script setup lang="ts">
import { onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { AlertCircle, ChevronDown, Plug, RefreshCw } from 'lucide-vue-next'
import type { Context, GatewayMetrics, PluginMetrics } from '../../types'
import type { PluginDraft } from './PolicyRules'
import { message } from './shared'

const props = defineProps<{
  ctx:Context; draft:PluginDraft; aiBound:boolean; readOnly:boolean; wasEnabled:boolean
}>()
const stats = shallowRef<PluginMetrics>()
const loading = ref(false)
const error = ref('')
let requested = false
let closed = false
onBeforeUnmount(() => { closed = true })

// Read an instance snapshot only on demand. This never calls the selected plugin.
async function refresh() {
  if (loading.value) return
  requested = true
  loading.value = true
  error.value = ''
  try {
    const { plugins } = await props.ctx.api<Pick<GatewayMetrics,'plugins'>>('/metrics')
    if (!closed) stats.value = plugins
  } catch (err) {
    if (!closed) error.value = message(err)
  } finally {
    if (!closed) loading.value = false
  }
}
watch(() => props.draft.enabled, enabled => {
  if (enabled && !requested) void refresh()
}, { immediate:true })
</script>

<template>
  <section class="plugin ops-stack">
    <label class="op-check plugin-option intro">
      <span class="op-symbol"><Plug :size="18"/></span>
      <span><strong>启用本机插件</strong>
        <span class="ops-tip">内置检查通过后、执行路由前调用。插件不可用时返回 503。</span>
      </span>
      <input v-model="draft.enabled" type="checkbox" aria-label="启用本机插件" :disabled="readOnly">
    </label>
    <template v-if="draft.enabled">
      <div class="ops-grid">
        <label>插件标识
          <input v-model.trim="draft.id" :readonly="readOnly" aria-label="插件标识" placeholder="team-auth-v1" maxlength="32" spellcheck="false">
          <span class="ops-tip">只填已安装的标识，支持字母、数字、横线和下划线。</span>
        </label>
        <label>调用超时（毫秒）
          <input v-model.number="draft.timeoutMs" :readonly="readOnly" aria-label="插件调用超时（毫秒）" type="number" min="0" max="5000" step="1">
          <span class="ops-tip">可填 1–5000。填 0 使用默认的 500 毫秒。</span>
        </label>
      </div>
      <div class="credential">
        <label>发送给插件的内容
          <select v-model="draft.credential" :disabled="readOnly" aria-label="插件凭据范围">
            <option value="none">仅请求信息</option>
            <option value="bearer" :disabled="aiBound">转交 Bearer</option>
          </select>
        </label>
        <div v-if="draft.credential === 'bearer'" class="warning">
          <AlertCircle :size="15"/>
          <span v-if="aiBound">已绑定 AI 路由，请改选「仅请求信息」或解除 AI 路由绑定。</span>
          <span v-else>仅交给受信任的插件。客户端必须提供 Authorization Bearer，网关会从回源请求中移除该凭据。</span>
        </div>
        <span v-else class="ops-tip">发送请求标识、版本、路由、策略、方法和已认证的调用方标识，排除正文与凭据。{{ aiBound ? 'AI 路由仍需内置密钥或调用方认证。' : '' }}</span>
      </div>
      <label class="op-check plugin-option">
        <input type="checkbox" v-model="draft.report" :disabled="readOnly" aria-label="发送完成报告">
        <span><strong>发送完成报告</strong>
          <span class="ops-tip">报告终态、字节数和已知 Token 用量。长流会持续占用报告名额，名额用完时拒绝新请求。</span>
          <span v-if="draft.report" class="billing">可能重复投递或丢失。计费需由插件按请求标识去重并对账。</span>
        </span>
      </label>
      <section class="monitor" aria-label="本机插件实例统计">
        <div class="monitor-title">
          <strong>实例统计</strong>
          <span>全部插件 · {{ loading ? '读取中…' : '当前进程' }}</span>
          <button type="button" class="op-icon" :disabled="loading" aria-label="刷新实例统计" title="刷新实例统计" @click="refresh">
            <RefreshCw :size="14" :class="{'op-spin':loading}"/>
          </button>
        </div>
        <p v-if="error" class="ops-tip" role="status">无法读取统计。{{ error }}</p>
        <details v-else-if="stats" :open="stats.reportFailed > 0">
          <summary>
            <span>授权并发 <b>{{ stats.inFlight }} / {{ stats.concurrencyLimit }}</b></span>
            <span>报告占用 <b>{{ stats.reportPending }} / {{ stats.reportCapacity }}</b></span>
            <ChevronDown :size="14"/>
          </summary>
          <dl>
            <div><dt>授权放行</dt><dd>{{ stats.allowed }}</dd></div>
            <div><dt>拒绝</dt><dd>{{ stats.denied }}</dd></div>
            <div><dt>通信异常</dt><dd>{{ stats.unavailable }}</dd></div>
            <div><dt>容量不足</dt><dd>{{ stats.busy }}</dd></div>
            <div><dt>报告已确认</dt><dd>{{ stats.reportAcknowledged }}</dd></div>
            <div><dt>报告重试</dt><dd>{{ stats.reportRetries }}</dd></div>
            <div><dt>最终未确认</dt><dd :class="{failed:stats.reportFailed}">{{ stats.reportFailed }}</dd></div>
          </dl>
          <p v-if="stats.reportFailed" class="warning"><AlertCircle :size="15"/>有完成报告未获确认，请核对插件侧记录。</p>
          <p class="ops-tip">统计汇总全部插件。请在测试路由单独验证当前插件是否可用。</p>
        </details>
        <p v-else-if="!loading" class="warning" role="status">
          <AlertCircle :size="15"/><span>实例未启用插件。可先保存草案，发布前请配置 GATEPINE_PLUGIN_DIR 并重启网关。</span>
        </p>
      </section>
    </template>
    <p v-else-if="wasEnabled" class="warning">
      <AlertCircle :size="15"/>发布后将停止对新请求调用此插件。请先核对绑定路由的认证与计量方式。
    </p>
    <p v-else class="ops-tip">使用外部认证或计量时，先在主机上安装插件并设置 GATEPINE_PLUGIN_DIR。每条 HTTP 或 HTTPS 路由最多绑定一个插件。</p>
  </section>
</template>

<style scoped>
.plugin {gap:14px}
.plugin-option {border:1px solid var(--line);border-radius:10px;padding:12px}
.plugin-option.intro {gap:12px;background:linear-gradient(115deg,var(--hover),var(--panel))}
.plugin-option:has(:checked) {border-color:#bbd1ff;background:var(--hover)}
.plugin-option:has(:disabled) {cursor:default}
.plugin-option strong {display:block;margin-bottom:2px}
.plugin-option input {flex:none}
.plugin-option.intro input {margin-left:auto}
.credential {display:grid;gap:7px}
.warning {display:flex;gap:8px;background:#fff6e9;color:#93501a;font-size:12px;border-radius:8px;padding:9px 11px;line-height:1.65}
.warning svg {margin-top:2px}
.billing {display:block;color:var(--navy);font-size:12px;line-height:1.65}
.monitor {border-top:1px solid var(--line);padding-top:8px;color:var(--muted);font-size:12px}
.monitor-title,summary {display:flex;align-items:center;gap:8px}
.monitor-title strong {color:var(--text);font-size:13px}
.monitor-title button,summary svg {margin-left:auto}
summary {padding:6px 0;cursor:pointer;flex-wrap:wrap;gap:6px 16px}
summary:focus-visible {outline:2px solid var(--blue);outline-offset:3px}
summary::-webkit-details-marker {display:none}
details[open] summary svg {transform:rotate(180deg)}
summary b {color:var(--navy);margin-left:4px}
dl {display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:10px;margin:4px 0 10px;padding:12px;background:var(--bg);border-radius:9px}
dd {font-size:14px;font-weight:600;color:var(--text);margin:2px 0 0}
dd.failed {color:var(--danger)}
details .ops-tip {margin-top:7px}
@media(max-width:520px) {
  .plugin-option.intro .op-symbol {display:none}
  dl {grid-template-columns:repeat(2,minmax(0,1fr))}
  summary {gap:5px 10px}
  summary b {display:block;margin:0}
}
</style>
