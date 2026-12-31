<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from 'vue'
import { Download, GitCompareArrows } from 'lucide-vue-next'
import type { PausedDraft } from './DraftRecovery'

const props = defineProps<{draft:PausedDraft;live:number}>()
const emit = defineEmits<{discard:[]}>()
const panel = ref<HTMLDialogElement>()
const downloaded = ref(false)
onMounted(() => panel.value?.showModal())
onBeforeUnmount(() => panel.value?.close())
function discard() {
  if (window.confirm('丢弃后将无法恢复旧草案，确定继续吗？')) emit('discard')
}
function download() {
  const link = document.createElement('a')
  const url = URL.createObjectURL(new Blob([props.draft.content], { type:'application/json' }))
  link.href = url
  link.download = 'gatepine-v' + props.draft.revision + '-draft.json'
  link.click()
  downloaded.value = true
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}
</script>

<template>
  <dialog ref="panel" aria-labelledby="draft-title" aria-describedby="draft-detail" @cancel.prevent="discard">
    <header><span><GitCompareArrows :size="20"/></span><h2 id="draft-title">草案的基础配置已变化</h2></header>
    <p id="draft-detail">旧草案基于 v{{ draft.revision }}。当前已加载线上 v{{ live }}，未合并草案中的改动。</p>
    <p role="status">{{ downloaded ? '请确认文件已保存，再丢弃旧草案并继续。' : '要保留改动，请先导出旧草案，再对照当前版本编辑。' }}</p>
    <footer>
      <button class="btn primary" autofocus @click="download"><Download :size="15"/>导出旧草案</button>
      <button class="btn ghost danger" @click="discard">丢弃旧草案</button>
    </footer>
  </dialog>
</template>

<style scoped>
dialog{width:min(440px,calc(100% - 28px));max-width:none;border:1px solid var(--line);border-radius:16px;padding:22px;color:var(--text);box-shadow:0 18px 70px #0d2e6333}
dialog::backdrop{background:#14284b55;backdrop-filter:blur(3px)}
header,footer,span{display:flex;align-items:center;gap:10px}
header{margin-bottom:16px}
span{display:grid;place-items:center;flex:none;width:36px;height:36px;background:var(--soft);border-radius:11px;color:var(--blue)}
p{margin-top:7px;font-size:13px;color:var(--muted)}
footer{margin-top:21px;flex-flow:row-reverse wrap}
@media(max-width:380px){footer{align-items:stretch;flex-direction:column}}
</style>
