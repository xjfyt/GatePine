<script setup lang="ts">
import { computed } from 'vue'
import { Cable, ChevronRight, CircleAlert, MemoryStick, Puzzle, Radio, ServerOff } from 'lucide-vue-next'
import type { GatewayMetrics } from '../../types'
import { dashboardLinks, type DashboardLink } from './dashboard'
import { bytes, compact, count } from './display'
import { failed } from './logFilter'

const props = defineProps<{ metrics:GatewayMetrics; excluded:number; prefix:string }>()
const emit = defineEmits<{ errors:[] }>()
const icons = {logs:CircleAlert,nodes:ServerOff,plugins:Puzzle,sessions:Cable,streams:Radio,process:MemoryStick}
const links = computed(() => {
  const errors = props.metrics.logs.reduce((n,row) => n + Number(failed(row)),0)
  return dashboardLinks(props.metrics,props.excluded,errors).map(item => {
    const {target,value,detail} = item
    const reading = value == null ? '' : target === 'process' ? bytes(value) : count(value)
    return { ...item, label:detail + (reading ? ' ' + reading : ''),
      text:target !== 'process' && value && value >= 10000 ? compact(value) : reading }
  })
})
function visit(target:DashboardLink['target']) {
  if (target === 'logs') return emit('errors')
  const panel = document.getElementById(props.prefix + target)
  if (!panel) return
  const details = panel.querySelector('details')
  if (details) details.open = true
  panel.focus({preventScroll:true})
  panel.scrollIntoView({block:'start'})
}
</script>

<template>
  <div v-if="links.length" class="shortcuts" role="group" aria-label="概览快捷入口"
       :class="{quiet:links.length===1 && links[0].target==='process'}">
    <button v-for="link in links" :key="link.target" :class="[link.target,link.tone]"
            :aria-controls="link.target==='logs' ? undefined : prefix+link.target"
            :aria-label="link.label" :title="link.label" @click="visit(link.target)">
      <component :is="icons[link.target]" :size="14" />
      {{ link.name }}<b v-if="link.text">{{ link.text }}</b><ChevronRight :size="13" />
    </button>
  </div>
</template>

<style scoped>
.shortcuts { grid-column:1/-1; display:flex; flex-wrap:wrap; align-items:center; gap:4px 10px;
  border-top:1px solid var(--subline); padding:5px 12px; background:linear-gradient(105deg,#f6f9ff,#fff) }
button { gap:6px; border-radius:7px; padding:4px 10px; min-height:32px; color:#455c7c; font-size:13px }
button svg { color:var(--blue) }
button svg:last-child { opacity:.72 }
button:hover,button:focus-visible { background:#eaf1ff }
button b { color:var(--text); font-weight:620 }
.error,.error svg,.error b { color:var(--danger) }
.notice,.notice svg,.notice b { color:#955617 }
.process { margin-left:auto }
@container overview (width > 740px) { .quiet { display:none } }
@container overview (max-width:740px) {
  .shortcuts { display:grid; grid-template-columns:repeat(2,minmax(0,1fr)); padding:4px 7px; gap:0 5px }
  button { justify-content:flex-start; min-height:38px; font-size:12px; gap:5px; padding:4px 6px; flex-wrap:wrap }
  button svg:last-child { margin-left:auto }
  button:nth-child(odd):last-child { grid-column:1/-1 }
  .process { margin-left:0 }
}
@container overview (max-width:345px) {
  button { padding-inline:4px; gap:4px }
  button:not(:last-child:nth-child(odd)) svg:last-child { display:none }
}
</style>
