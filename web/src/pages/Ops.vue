<script setup lang="ts">
import { defineAsyncComponent, h, ref } from 'vue'
import { KeyRound, ScanEye } from 'lucide-vue-next'
import type { Context } from '../types'
import Certificates from '../components/ops/Certificates.vue'
import Policies from '../components/ops/Policies.vue'
import Releases from '../components/ops/Releases.vue'
import Audit from '../components/ops/Audit.vue'
import AccessKeys from '../components/ops/AccessKeys.vue'
import Users from '../components/ops/Users.vue'
import '../components/ops/ops.css'

defineProps<{ ctx: Context }>()
const temporary = ref(false)
const SiteGrants = defineAsyncComponent({
  loader:()=>import('../components/site/SiteGrants.vue'),
  loadingComponent:{render:()=>h('p',{role:'status'},'正在加载临时授权…')},
  errorComponent:{render:()=>h('p',{role:'alert'},'临时授权页面加载失败，请保存草案后刷新页面。')},
})
</script>

<template>
  <section class="gp-ops">
    <Certificates v-if="ctx.page==='certificates'" :ctx="ctx" />
    <Policies v-else-if="ctx.page==='policies'" :ctx="ctx" />
    <Releases v-else-if="ctx.page==='releases'" :ctx="ctx" />
    <Audit v-else-if="ctx.page==='audit'" :ctx="ctx" />
    <div v-else-if="ctx.page==='keys' && ctx.role==='admin'" class="ops-stack">
      <div role="group" aria-label="授权类型" class="access-mode">
        <button :aria-pressed="!temporary" @click="temporary=false"><KeyRound :size="15"/>管理密钥</button>
        <button :aria-pressed="temporary" @click="temporary=true"><ScanEye :size="16"/>临时站点查看</button>
      </div>
      <SiteGrants v-if="temporary" :ctx="ctx"/>
      <AccessKeys v-else :ctx="ctx"/>
    </div>
    <Users v-else-if="ctx.page==='users' && ctx.role==='admin'" :ctx="ctx" />
    <div v-else class="ops-card ops-empty"><strong>需要管理员权限</strong><span>请使用管理员账号登录后再管理用户与访问密钥。</span></div>
  </section>
</template>

<style scoped>
.access-mode {display:flex;justify-self:start;gap:3px;border-radius:11px;padding:4px;background:#e8eef8;max-width:100%}
.access-mode button {padding:7px 15px;min-height:34px;font-size:13px;font-weight:550;color:#4f617e;border-radius:8px}
.access-mode button[aria-pressed=true] {background:white;color:var(--blue);box-shadow:0 2px 6px #2845941c}
@container ops (max-width:385px){
  .access-mode {display:grid;grid-template-columns:1fr 1.2fr;justify-self:stretch}
  .access-mode button {padding:8px 2px;gap:5px}
}
</style>
