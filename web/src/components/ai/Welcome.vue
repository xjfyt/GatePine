<script setup lang="ts">
import { ArrowRight, BrainCircuit, Check, ChevronRight, Network, Route, Server, ShieldCheck, Waypoints } from 'lucide-vue-next'
import { presets } from './presets'

defineProps<{allowed:boolean;listener:boolean;routes:number}>()
defineEmits<{navigate:[page:string];create:[]}>()
</script>

<template>
  <div class="intro panel">
    <div class="intro-copy">
      <h2>用一个入口连接多个模型</h2>
      <p>应用通过 OpenAI 兼容接口调用模型别名。按任务分配对话、向量和无状态 Responses 请求，为每个部署设置并发与分钟额度。</p>
      <button v-if="!allowed" class="btn" @click="$emit('navigate','routes')">查看路由 <ArrowRight :size="15"/></button>
      <button v-else-if="!listener" class="btn primary" @click="$emit('navigate','listeners')">配置监听器 <ArrowRight :size="15"/></button>
      <button v-else-if="!routes" class="btn primary" @click="$emit('navigate','routes')">配置 AI 路由 <ArrowRight :size="15"/></button>
      <button v-else class="btn primary" @click="$emit('create')">新增部署 <ArrowRight :size="15"/></button>
    </div>
    <div class="graph" aria-hidden="true">
      <svg viewBox="0 0 350 190" fill="none" stroke-width="1.5">
        <path d="M40 95H162M174 95H305M174 95C265 95 218 36 302 36M174 95C265 95 218 154 302 154" stroke="#b8d0fc"/>
        <path d="M40 95H162M174 95H305M174 95C265 95 218 36 302 36M174 95C265 95 218 154 302 154" stroke="#4785ff" stroke-dasharray="2 16" stroke-linecap="round"/>
        <circle cx="106" cy="95" r="3.5" fill="#477ffa" stroke="white"/>
        <circle cx="245" cy="61" r="3.5" fill="#477ffa" stroke="white"/>
      </svg>
      <i class="client"><Waypoints :size="21"/></i>
      <i class="brain"><BrainCircuit :size="30"/></i>
      <i v-for="n in 3" :key="n" class="node" :style="{top:(n*59 - 23) + 'px'}"><Server :size="17"/></i>
    </div>
  </div>
  <div class="steps panel">
    <div class="step">
      <i><Network :size="19"/></i>
      <div><h3>接入 HTTP 或 HTTPS</h3><p>{{ listener ? '已配置可用于模型请求的监听器。' : '为模型接口创建监听器，或复用现有端口。' }}</p></div>
      <button @click="$emit('navigate','listeners')">{{ listener ? '查看' : '监听器' }}<ChevronRight :size="14"/></button>
    </div>
    <div class="step">
      <i><Route :size="19"/></i>
      <div><h3>创建 AI 路由</h3><p>{{ routes ? '已有 ' + routes + ' 条 AI 路由。每条路由至少需要一个部署。' : '选择「AI 网关」动作，绑定含 API Key 或业务调用方的策略。' }}</p></div>
      <button @click="$emit('navigate','routes')">路由规则<ChevronRight :size="14"/></button>
    </div>
    <div class="step">
      <i><ShieldCheck :size="19"/></i>
      <div><h3>绑定模型并发布</h3><p>选择已有服务，或使用 {{ presets.length }} 个供应商预设。按模型能力选择任务类型，再设置供应商密钥。</p></div>
      <button @click="$emit('navigate','services')">上游服务<ChevronRight :size="14"/></button>
    </div>
  </div>
  <div class="note"><Check :size="15"/> {{ allowed ? '建议将 AI 路由和模型部署一起保存到草案，预览后统一发布。' : '当前为只读权限。发布后的模型部署和调用指标将在这里显示。' }}</div>
</template>

<style scoped>
.intro { display:flex;align-items:center;justify-content:space-between;gap:12px;position:relative;overflow:hidden;padding:40px clamp(25px,4vw,64px);background:linear-gradient(104deg,#fff 30%,#f5f9ff 65%,#e9f2ff) }
.intro::before { content:"";position:absolute;inset:0;pointer-events:none;background:radial-gradient(#528eff44 .8px,transparent .9px) 0/16px 16px;mask-image:linear-gradient(90deg,transparent 37%,black) }
.intro-copy { position:relative;max-width:430px }
h2 { font-size:clamp(20px,2vw,26px);letter-spacing:-.03em }
p,.note { color:var(--muted);font-size:13px;line-height:1.8 }
.intro p { margin:10px 0 22px;font-size:14px }
.graph { flex:none;position:relative;width:350px;height:190px }
i { display:grid;place-items:center;color:var(--blue);font-style:normal;width:40px;height:40px;border-radius:12px;background:var(--soft) }
.graph i { position:absolute;transform:translate(-50%,-50%);border:1px solid #c7dcff;background:white;box-shadow:0 4px 10px #14469c0e,0 2px 4px #14469c08 }
.graph .client { top:50%;left:40px;width:48px;height:48px }
.graph .node { left:303px }
.graph .brain { top:50%;left:170px;width:68px;height:68px;color:white;border-radius:20px;background:linear-gradient(150deg,#5599ff,#1755d5);box-shadow:0 7px 14px #2053d229,0 0 0 10px #377cf410,0 0 0 22px #377cf409 }
.steps { display:grid;grid-template-columns:repeat(3,minmax(0,1fr));padding:26px 0 }
.step { display:grid;grid-template-rows:auto 1fr auto;gap:12px;padding:0 clamp(20px,2vw,38px) }
.step + .step { border-left:1px solid var(--subline) }
.step h3 { margin-bottom:6px }
.step button { justify-self:start;gap:3px;color:var(--blue);font-weight:550;font-size:13px;padding:3px 0 }
.step button:hover { text-decoration:underline;text-underline-offset:3px }
.note { display:flex;align-items:center;gap:6px;justify-content:center;font-size:12px }
@media(max-width:1020px) {
  .graph { margin:-15px -34px;transform:scale(.8) }
}
@media(max-width:810px) {
  .intro { padding:28px }
  .graph { margin:-32px -58px;transform:scale(.66) }
}
@media(max-width:680px) {
  .intro { padding:24px 20px }
  .graph { display:none }
  .steps { grid-template-columns:1fr;padding:0 18px }
  .step { padding:18px 0;grid-template-columns:auto 1fr;grid-template-rows:auto auto;gap:5px 12px }
  .step i { width:34px;height:34px;border-radius:10px }
  .step + .step { border:0;border-top:1px solid var(--subline) }
  .step button { grid-column:2 }
  .step h3 { margin-bottom:2px }
  .note { justify-content:start;align-items:baseline }
}
</style>
