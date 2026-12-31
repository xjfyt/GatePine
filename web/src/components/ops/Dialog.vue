<script setup lang="ts">
import { onMounted, onBeforeUnmount, ref, useId, type Component } from 'vue'
import { CircleAlert, LoaderCircle, X } from 'lucide-vue-next'
// Diagnostics can open this dialog before the lazy operations page is loaded.
import './ops.css'

const props = defineProps<{
  title:string; subtitle?:string; submit?:string; busy?:boolean
  danger?:boolean; error?:string; wide?:boolean; icon?:Component
}>()
const emit = defineEmits<{ close: []; submit: [] }>()
const titleId = useId()
const panel = ref<HTMLDialogElement>()

onMounted(() => panel.value?.showModal())
onBeforeUnmount(() => panel.value?.close())
function close() {
  if (!props.busy) emit('close')
}
</script>
<template>
  <dialog ref="panel" class="op-dialog" :class="{wide}" :aria-labelledby="titleId"
    :aria-describedby="subtitle ? titleId+'-subtitle':undefined" @cancel.prevent="close">
    <form autocomplete="off" @submit.prevent="!busy && submit && emit('submit')">
      <header>
        <span v-if="danger || icon" class="op-symbol" :class="{danger}">
          <component :is="danger ? CircleAlert : icon" :size="19"/>
        </span>
        <div>
          <h2 :id="titleId">{{ title }}</h2>
          <p v-if="subtitle" class="ops-tip" :id="titleId+'-subtitle'">{{ subtitle }}</p>
        </div>
        <button class="op-icon" type="button" :disabled="busy" aria-label="关闭" @click="close"><X :size="17"/></button>
      </header>
      <div class="op-fields ops-stack"><slot /></div>
      <footer>
        <p v-if="error" class="ops-failure" role="alert"><CircleAlert :size="15"/>{{ error }}</p>
        <button class="op-btn" type="button" :disabled="busy" @click="close">{{ submit ? '取消' : '关闭' }}</button>
        <button v-if="submit" class="op-btn primary" :class="{danger}" type="submit" :disabled="busy">
          <LoaderCircle v-if="busy" class="op-spin" :size="15"/>{{ busy ? '正在处理…' : submit }}
        </button>
      </footer>
    </form>
  </dialog>
</template>
