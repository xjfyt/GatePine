<script setup lang="ts">
import { computed } from 'vue'
import { Clock3, Globe2, ShieldCheck } from 'lucide-vue-next'
import { localTime, type Site } from './site'

const { site } = defineProps<{site:Site}>()
const metrics = [
  ['proxy','反向代理','#2967dd'],['static','静态站点','#08999a'],
  ['redirect','重定向','#8256cb'],['aggregate','聚合','#bc7918'],
] as const
const validity = computed(()=>{
  const cert = site.certificate
  if (!cert) return '明文 HTTP'
  if (cert.validNow) return '在有效期内'
  return Date.parse(cert.notBefore)>Date.parse(site.checkedAt) ? '尚未生效' : '已过期'
})
</script>

<template>
  <article class="site-summary" aria-label="可见的站点摘要">
    <header>
      <Globe2 :size="21"/>
      <h2>{{ site.host }}</h2>
      <span>{{ site.protocol.toUpperCase() }} · {{ site.port }}</span>
    </header>
    <section>
      <div class="line"><h3>路由类型</h3><b>共 {{ site.routes.total }} 条</b></div>
      <div class="bar" aria-hidden="true">
        <i v-for="[key,,tone] in metrics" :key="key" :style="{flex:site.routes[key],background:tone}"/>
      </div>
      <dl class="counts">
        <div v-for="[key,label,tone] in metrics" :key="key">
          <dt><i :style="{background:tone}"/>{{ label }}</dt><dd>{{ site.routes[key] }}</dd>
        </div>
      </dl>
      <p>其中精确路径 {{ site.routes.exactPath }} 条，灰度分流 {{ site.routes.canary }} 条</p>
    </section>
    <section>
      <div class="line">
        <h3><ShieldCheck :size="16"/>证书有效期</h3>
        <b :class="site.certificate ? site.certificate.validNow ? 'valid' : 'warning' : 'plain'">{{ validity }}</b>
      </div>
      <dl v-if="site.certificate" class="dates">
        <div><dt>生效</dt><dd>{{ localTime(site.certificate.notBefore) }}</dd></div>
        <div><dt>截至</dt><dd>{{ localTime(site.certificate.notAfter) }}</dd></div>
      </dl>
    </section>
    <footer>
      <span><Clock3 :size="13"/>核对时间 {{ localTime(site.checkedAt) }}（本地）</span>
      <p>仅含此入口与域名的直接配置，未探测业务可用性。</p>
    </footer>
  </article>
</template>

<style scoped>
.site-summary {container:summary / inline-size;min-width:0;border:1px solid var(--line);border-radius:15px;background:white;
  color:var(--text);overflow:hidden;overflow-wrap:anywhere;font-size:13px;font-variant-numeric:tabular-nums}
header,section,footer {padding:16px 19px}
header,.line,h3,span,dt {display:flex;align-items:center;gap:7px}
header {background:linear-gradient(115deg,#edf4ff,#f7fbff);color:var(--blue);gap:10px;flex-wrap:wrap}
header h2 {color:var(--navy);font-size:18px;line-height:1.3;flex:1 1 140px;min-width:0}
header span,.line b {font-size:12px;font-weight:580;white-space:nowrap}
header span {border:1px solid #dce8ff;background:#fff;padding:3px 9px;border-radius:6px}
section+section,footer {border-top:1px solid var(--subline)}
.line {justify-content:space-between;flex-wrap:wrap}
h3 {font-size:14px;font-weight:600}
h3 svg,.line b {color:var(--blue)}
.line .valid {color:#00776b}
.line .warning {color:#984c0a}
.line .plain,dt,p,footer {color:var(--muted)}
.bar {display:flex;height:6px;border-radius:4px;overflow:hidden;margin:12px 0}
dl {display:grid;gap:10px 12px;margin:0}
.counts {grid-template-columns:repeat(4,minmax(0,1fr));margin-bottom:9px}
dt,p,footer {font-size:12px}
dt i {border-radius:50%;width:7px;height:7px;flex:none}
dd {margin:2px 0 0;font-size:19px;font-weight:610}
.dates {grid-template-columns:repeat(2,minmax(0,1fr));margin-top:10px}
.dates dd {font-size:13px;font-weight:500}
footer {background:#f9fbff;padding-block:12px}
footer span {color:#405473;flex-wrap:wrap}
footer p {margin:3px 0 0}
@container summary (max-width:410px){
  header,section,footer{padding:13px}
  .counts {grid-template-columns:repeat(2,minmax(0,1fr))}
  .dates {grid-template-columns:minmax(0,1fr)}
  header h2 {font-size:16px}
  header {display:grid;grid-template-columns:21px minmax(0,1fr);gap:6px 10px}
  header span {grid-column:2;margin:0;justify-self:start}
}
</style>
