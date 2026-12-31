<script setup lang="ts">
import { ref } from 'vue'
import { Download, FileUp } from 'lucide-vue-next'
import type { Config, Context } from '../../types'
import { exportCopy, pauseDraft } from '../ops/DraftRecovery'
const props = defineProps<{ctx:Context;published:Config;disabled:boolean}>()
const emit = defineEmits<{load:[file:File]}>()
const error = ref('')
function save() {
  if (props.disabled) return
  const ctx = props.ctx
  const draft = pauseDraft(location.origin,ctx,{revision:ctx.revision,config:props.published},ctx.config)
  if (!draft) return
  try {
    const link = document.createElement('a')
    const url = URL.createObjectURL(exportCopy(draft))
    link.href = url
    link.download = 'gatepine-v'+draft.revision+'-recovery.json'
    link.click()
    setTimeout(()=>URL.revokeObjectURL(url),1000)
    error.value = ''
  } catch (e) { error.value = (e as Error).message }
}
function load(event:Event) {
  const input = event.target as HTMLInputElement
  const file = input.files?.[0]
  input.value = ''
  if (file && !props.disabled && !props.ctx.dirty) emit('load',file)
}
</script>

<template>
  <div class="recovery">
    <button v-if="ctx.dirty" type="button" class="btn small" :disabled="disabled" @click="save">
      <Download :size="14"/>导出恢复副本
    </button>
    <label v-else class="btn small"><FileUp :size="14"/>载入恢复副本
      <input type="file" accept=".json,application/json" :disabled="disabled" @change="load"/>
    </label>
    <p>{{ ctx.dirty ? '保存原始基线和已保存的草案，不含上方未载入的编辑。副本是明文，请妥善保管。' : '从基线比较后再恢复。仅使用自己保存的副本，最大 8 MiB。' }}</p>
    <p v-if="error" role="alert">{{ error }}</p>
  </div>
</template>

<style scoped>
.recovery{padding:12px;background:var(--hover);border-radius:10px;display:flex;align-items:center;gap:12px;color:var(--muted);font-size:12px}
.recovery .btn{flex:none;position:relative;overflow:hidden}
label:focus-within{outline:2px solid var(--blue)}
input{opacity:0;cursor:pointer;position:absolute;inset:0;width:100%;height:100%}
p[role=alert]{color:var(--danger)}
@media(max-width:520px){.recovery{align-items:flex-start;flex-direction:column;gap:6px}}
</style>
