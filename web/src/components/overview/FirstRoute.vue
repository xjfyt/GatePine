<script setup lang="ts">
import { ArrowRight, Globe2, Network, Route, Server } from 'lucide-vue-next'
import type { Context } from '../../types'
defineProps<{ ctx:Context }>()
</script>

<template>
  <section class="panel setup">
    <div class="copy">
      <h2>{{ ctx.role === 'viewer' ? '等待首个站点上线' : ctx.dirty ? '继续配置网关' : '接入第一个站点' }}</h2>
      <p v-if="ctx.role === 'viewer'">管理员或运维人员发布路由后，这里将显示实时流量与耗时分布。</p>
      <p v-else-if="ctx.dirty">当前有未发布的配置。核对路由和监听地址后，点击右上角的「预览发布」。</p>
      <p v-else>在网站管理中配置反向代理、静态网站或混合站点。需要转发 TCP 或 UDP 时，从网络监听开始。</p>
      <div class="actions">
        <button class="btn primary" @click="ctx.navigate('sites')">网站管理<ArrowRight :size="15" /></button>
        <button class="btn" @click="ctx.navigate('listeners')"><Network :size="15" />网络监听</button>
      </div>
    </div>
    <div class="flow" aria-hidden="true">
      <svg viewBox="0 0 300 210" preserveAspectRatio="none" fill="none">
        <path d="M30 105H153M138 105H258M138 105H174Q202 105 202 76V66Q202 38 230 38H258M138 105H174Q202 105 202 134V144Q202 172 230 172H258" />
        <circle cx="78" cy="105" r="4"/><circle cx="202" cy="73" r="4"/><circle cx="222" cy="171" r="4"/>
      </svg>
      <span><Globe2 :size="20"/></span>
      <img src="/pine.svg" width="60" height="60" alt="">
      <span><Server :size="18"/></span>
      <span><Route :size="18"/></span>
      <span><Server :size="18"/></span>
    </div>
  </section>
</template>

<style scoped>
.setup { min-height:262px; position:relative; overflow:hidden; display:flex; align-items:center; container-type:inline-size; background:linear-gradient(105deg,#fff 30%,#edf5ff) }
.setup::before { content:''; position:absolute; inset:0; background-image:radial-gradient(#719fea55 1px, transparent 1px); background-size:14px 14px; mask:linear-gradient(90deg,transparent 38%,#000 95%) }
.copy { position:relative; padding:26px clamp(20px,5cqw,42px); max-width:58% }
h2 { font-size:clamp(19px,3.1cqw,24px); margin:0 0 8px; letter-spacing:-.02em }
p { color:var(--muted); font-size:13.5px; line-height:1.85; text-wrap:pretty }
.actions { display:flex; align-items:center; gap:10px; margin-top:21px; flex-wrap:wrap }
.flow { position:absolute; right:2.5%; width:41%; height:210px }
.flow > svg { width:100%;height:100%; stroke:#8fb5f9; stroke-width:1.5 }
.flow circle { stroke:white; stroke-width:2; fill:#386ce4 }
.flow span,.flow img { position:absolute; top:50%; left:86%; transform:translate(-50%,-50%); box-shadow:0 6px 16px #2352ba19 }
.flow span { width:41px; height:41px; display:grid; place-items:center; color:var(--blue); background:#fff; border:1px solid #d0e1fc; border-radius:12px }
.flow img { left:46%; border-radius:16px; box-shadow:0 6px 18px #194db544,0 0 0 9px #3873e910,0 0 0 20px #3873e908 }
.flow span:first-of-type { left:10% }
.flow span:nth-of-type(2) { top:18% }
.flow span:last-of-type { top:82% }
@container (width < 550px) {
  .flow { display:none }
  .copy { max-width:100% }
}
</style>
