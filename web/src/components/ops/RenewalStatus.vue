<script setup lang="ts">
import { computed } from 'vue'
import { CalendarClock, CircleAlert, Clock3, GitCommitHorizontal, ShieldCheck } from 'lucide-vue-next'
import Dialog from './Dialog.vue'
import { dateTime } from './shared'
import type { RenewalView } from './RenewalStatus'

const props = defineProps<{ id:string; revision:number; state:RenewalView }>()
defineEmits<{ close:[] }>()
const report = computed(() => props.state.report)
</script>
<template>
  <Dialog title="续期记录" :subtitle="id+' · 当前配置 v'+revision" :icon="CalendarClock" @close="$emit('close')">
    <div v-if="state.notes.length" class="notices" :class="{warning:state.attention}">
      <CircleAlert :size="16"/><div><p v-for="text in state.notes" :key="text">{{ text }}</p></div>
    </div>
    <template v-if="report">
      <div class="times">
        <div><span>上次检查成功</span><strong>{{ dateTime(report.lastSuccessAt) }}</strong></div>
        <div><span>预计下次检查</span><strong>{{ dateTime(report.nextCheckAt) }}</strong></div>
      </div>
      <ol>
        <li>
          <i><Clock3 :size="16"/></i>
          <div><h3>续期检查</h3><p class="ops-tip">本轮开始于 {{ dateTime(report.attemptedAt) }}</p></div>
          <span class="op-tag" :class="{warn:report.status==='failed'}">{{ report.stage }}</span>
        </li>
        <li>
          <i><GitCommitHorizontal :size="16"/></i>
          <div><h3>版本发布</h3>
            <p class="ops-tip">{{ report.revision===undefined ? '本轮没有版本记录' :
              '报告版本 v'+report.revision+(report.historical ? ' · 与当前版本不一致' : '') }}</p>
          </div>
          <span class="op-tag">{{ report.deployment }}</span>
        </li>
        <li>
          <i><ShieldCheck :size="16"/></i>
          <div><h3>TLS 握手</h3>
            <p class="ops-tip">{{ report.lastVerifiedAt ? '最近通过于 '+dateTime(report.lastVerifiedAt) : '暂无通过记录' }}</p>
          </div>
          <span class="op-tag" :class="{warn:report.handshake==='本轮失败'}">{{ report.handshake }}</span>
        </li>
      </ol>
      <p class="ops-tip">握手结果仅对应续期任务指定的入口。未到续期窗口时只检查证书信息。时间按本地时区显示。</p>
    </template>
  </Dialog>
</template>
<style scoped>
.notices,.times { display:flex; gap:10px; color:var(--navy); background:var(--soft); padding:13px 15px; border-radius:10px; font-size:12px; line-height:1.7 }
.notices svg { margin-top:2px }
.notices p+p { margin-top:6px }
.notices.warning { background:#fff6e8; color:#864d0d }
.times { gap:14px; flex-wrap:wrap; background:linear-gradient(120deg,#eff5ff,#f8faff); border:1px solid #e1eaf8; font-variant-numeric:tabular-nums }
.times div { flex:1 0 160px }
.times strong { display:block; color:var(--navy); font-size:13px; font-weight:620 }
.times span { color:var(--muted) }
ol { padding:0; margin:0; list-style:none }
li { position:relative; display:grid; grid-template-columns:auto minmax(0,1fr) auto; align-items:center; gap:10px; padding:9px 0 }
li:not(:last-child)::before { content:''; position:absolute; left:15px; top:50%; height:100%; border-left:1px solid #ccdafa }
li i { position:relative; display:grid; width:31px; height:31px; place-items:center; border-radius:50%; color:var(--blue); background:var(--panel); border:1px solid #ccdafa }
h3 { font-size:13px; font-weight:600; margin:0 }
@media(max-width:420px) {
  li { grid-template-columns:auto minmax(0,1fr) }
  li i { grid-row:1/3 }
  li .op-tag { grid-column:2; justify-self:start }
  .times div { flex-basis:100% }
}
</style>
