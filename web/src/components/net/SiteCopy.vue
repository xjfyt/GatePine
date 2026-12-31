<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { ArrowRight, CopyPlus, FileKey2, Layers3, Network, Route as RouteIcon } from 'lucide-vue-next'
import type { Config } from '../../types'
import { address, copySiteDraft, planSiteCopy, routeBehavior, type Site } from './resources'
import { siteCoverage, siteResources, type CertificateInfo } from './siteInsight'

const props = defineProps<{
  config: Config
  site: Site
  published?: Config
  revision: number
  certificates?: CertificateInfo[]
  loading: boolean
  dirty: boolean
}>()
const emit = defineEmits<{ save:[config: Config, message: string], cancel: [] }>()
const field = ref<HTMLInputElement>()
const domain = ref('')
const checked = ref(false)
const checkedCert = ref(false)
const error = ref('')
const plan = computed(() => {
  try {
    return { copy: planSiteCopy(props.config, props.site, domain.value), issue: '' }
  } catch (e) {
    return { copy: undefined, issue: (e as Error).message }
  }
})
const host = computed(() => plan.value.copy?.host ?? '')
const coverage = computed(() => siteCoverage(host.value, props.site.listener, props.config, props.published,
  props.revision, props.certificates))
const tls = computed(() => props.site.listener.protocol === 'https')
const needsCheck = computed(() => tls.value && coverage.value.state !== 'matched')
const resources = computed(() => siteResources(props.site.routes, props.config, false))
const plugins = computed(() => [...new Set(props.config.policies.flatMap(p =>
  p.plugin && resources.value.policies.has(p.id) ? [p.plugin.id] : []))])
const ai = computed(() => props.site.routes.some(r => r.action === 'ai'))
const hasRedirect = computed(() => props.site.routes.some(r => r.action === 'redirect'))
const accepted = computed(() => !!host.value && checked.value && (!needsCheck.value || checkedCert.value)
  && !(tls.value && props.loading))
watch([host, () => props.revision, () => props.site, () => props.config], () => {
  checked.value = checkedCert.value = false
  error.value = ''
}, { flush:'sync' })
onMounted(() => field.value?.focus())
function save() {
  if (!accepted.value) return
  try {
    const cfg = copySiteDraft(props.config, props.site, domain.value, accepted.value)
    emit('save', cfg, ai.value ? '已复制路由到草案，请在 AI 网关为新域名单独添加部署。' : '已复制到草案，请核对新站点后再预览发布。')
  } catch (e) {
    error.value = (e as Error).message
  }
}
</script>

<template>
  <form class="net-form net-compose" @submit.prevent="save">
    <div class="net-main">
      <h3 class="net-subtitle"><Network :size="16"/>同一入口下的新域名</h3>
      <div class="source">
        <span>{{ site.host }}</span><ArrowRight :size="14" aria-hidden="true"/>
        <b>{{ host || '新站点' }}</b>
      </div>
      <p class="net-note">{{ dirty ? '从当前草案复制' : '源版本 v' + revision }} · {{ site.listener.protocol.toUpperCase() }}
        {{ address(site.listener.bind, site.listener.port) }} · {{ site.listener.id }}</p>
      <label>新域名
        <input ref="field" v-model="domain" required placeholder="preview.example.com" spellcheck="false"
          maxlength="254" autocomplete="off" :aria-invalid="!!domain.trim() && !!plan.issue"
          :aria-describedby="domain.trim() && plan.issue ? 'site-copy-issue' : undefined"/>
      </label>
      <p v-if="domain.trim() && plan.issue" id="site-copy-issue" class="net-error" role="alert">{{ plan.issue }}</p>
      <p v-if="plan.copy?.overlaps.length" class="caution">
        新域名也匹配 {{ plan.copy.overlaps.join('、') }}。请试算新路由对原流量的影响。
      </p>
      <div v-if="tls && host" class="cert" :class="{ caution:needsCheck }" role="status">
        <FileKey2 :size="16"/>
        <span v-if="loading">正在读取证书名称…</span>
        <span v-else>{{ coverage.text }}。{{ needsCheck ? '请先在草案中补齐证书绑定，再预览发布。' : '发布后请核实实际握手。' }}</span>
      </div>
      <div class="review">
        <b>确认复用范围</b>
        <p>沿用原入口和匹配条件。服务、策略和静态目录继续共享，修改它们可能同时影响两个站点。调用方身份与策略额度保持共用。</p>
        <p v-if="plugins.length" class="important">新流量也会经过策略引用的插件 {{ plugins.join('、') }}。请核对身份校验与用量上报范围。</p>
        <p v-if="hasRedirect">原有重定向目标保持不变，请检查是否仍指向原域名。</p>
        <p v-if="site.routes.some(r => r.aggregate)" class="important">JSON 聚合将沿用所有来源和读取路径。请确认新域名下的调用方有权读取这些内容。</p>
        <p v-if="site.routes.some(r => r.affinity)" class="important">分组设置会保留。新路由标识会参与分组，同一来源或调用方可能进入不同版本或节点。</p>
        <p v-if="ai" class="important">仅复制 AI 路由。发布前请单独添加模型部署，供应商凭据引用不会复制。</p>
        <label class="net-check">
          <input v-model="checked" type="checkbox" :disabled="!host" required/>
          我已核对共享的监听器、服务、访问策略与目录
        </label>
        <label v-if="host && needsCheck && !loading" class="net-check">
          <input v-model="checkedCert" type="checkbox" required/>
          我知道新域名的 HTTPS 证书仍需核对
        </label>
      </div>
      <p v-if="error" class="net-error" role="alert">{{ error }}</p>
    </div>
    <aside class="net-rail">
      <h3><RouteIcon :size="16"/>新增 {{ site.routes.length }} 条路由</h3>
      <div class="routes">
        <div v-for="(rule,i) in site.routes.slice(0,8)" :key="rule.id">
          <b>{{ rule.pathPrefix }} · {{ routeBehavior(rule) }}</b>
          <small>{{ rule.id }} → {{ plan.copy?.ids[i] || '新标识' }}</small>
        </div>
        <small v-if="site.routes.length > 8">另有 {{ site.routes.length - 8 }} 条，请在预览时核对完整清单。</small>
      </div>
      <h3><Layers3 :size="16"/>沿用的资源</h3>
      <dl>
        <dt>服务</dt><dd>{{ [...resources.services].join('、') || '无' }}</dd>
        <dt>策略</dt><dd>{{ [...resources.policies].join('、') || '无绑定策略' }}</dd>
        <dt v-if="resources.folders.size">静态目录</dt><dd v-if="resources.folders.size">{{ [...resources.folders].join('、') }}</dd>
        <dt v-if="tls">入口证书</dt><dd v-if="tls">{{ site.listener.certificateIds.join('、') || '未绑定' }}</dd>
      </dl>
      <p class="net-note">只保存到草案。请另行配置 DNS，核对访问范围后再发布。</p>
    </aside>
    <div class="net-foot">
      <button class="btn" type="button" @click="emit('cancel')">取消</button>
      <button class="btn primary" type="submit" :disabled="!accepted"><CopyPlus :size="15"/>复制到草案</button>
    </div>
  </form>
</template>

<style scoped>
.source,.cert { display:flex;align-items:center;gap:10px;color:var(--navy);background:var(--soft);padding:12px 14px;border-radius:9px }
.source { flex-wrap:wrap }
.source span { color:var(--net-muted) }
.source b { color:var(--blue) }
.cert,.review,.caution { font-size:13px;line-height:1.7 }
.cert svg { flex:none }
.caution { color:#835017;background:#fff6e8;padding:10px 12px;border-radius:9px }
.review { display:grid;gap:10px;border-top:1px solid var(--subline);padding-top:16px }
.review p,small,dt { color:var(--net-muted) }
.review .important { color:#835017 }
.routes { display:grid;gap:8px }
.routes div { display:grid;gap:3px }
.routes small { font-size:12px }
dl { margin:0;display:grid;grid-template-columns:auto minmax(0,1fr);gap:8px 12px }
dd { margin:0 }
@media(max-width:920px) {
  .net-main { display:contents }
  .net-form.net-compose { display:grid;grid-template-columns:minmax(0,1fr);gap:14px;padding:16px 16px 0 }
  .net-rail { margin:0 -16px;padding:16px;gap:10px }
  .review { order:1;border:0;padding:0 }
  .net-error[role=alert]:not(#site-copy-issue) { order:2 }
  .net-compose > .net-foot { order:3;margin:0 -16px }
}
</style>
