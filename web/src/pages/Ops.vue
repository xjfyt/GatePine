<script setup lang="ts">
import type { Context } from '../types'
import Certificates from '../components/ops/Certificates.vue'
import Policies from '../components/ops/Policies.vue'
import Releases from '../components/ops/Releases.vue'
import Audit from '../components/ops/Audit.vue'
import AccessKeys from '../components/ops/AccessKeys.vue'
import Users from '../components/ops/Users.vue'
import '../components/ops/ops.css'

defineProps<{ ctx: Context }>()
</script>

<template>
  <section class="gp-ops">
    <Certificates v-if="ctx.page==='certificates'" :ctx="ctx" />
    <Policies v-else-if="ctx.page==='policies'" :ctx="ctx" />
    <Releases v-else-if="ctx.page==='releases'" :ctx="ctx" />
    <Audit v-else-if="ctx.page==='audit'" :ctx="ctx" />
    <AccessKeys v-else-if="ctx.page==='keys' && ctx.role==='admin'" :ctx="ctx" />
    <Users v-else-if="ctx.page==='users' && ctx.role==='admin'" :ctx="ctx" />
    <div v-else class="ops-card ops-empty"><strong>需要管理员权限</strong><span>请使用管理员账号登录后再管理用户与访问密钥。</span></div>
  </section>
</template>
