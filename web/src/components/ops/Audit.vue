<script setup lang="ts">
import { computed, ref } from 'vue'
import { ScrollText } from 'lucide-vue-next'
import Pager from './Pager.vue'
import type { Context } from '../../types'
import Search from './Search.vue'
import { usePage, dateTime, matches, useList } from './shared'

type Entry = { actor: string; action: string; detail: string; createdAt: string }
const { ctx, identities } = defineProps<{ctx:Context; identities?:boolean}>()
const labels: Record<string,string> = {
  'user.save':'保存账号', 'user.remove':'删除账号', 'user.role':'变更角色', 'user.disable':'停用账号', 'user.enable':'启用账号',
  'token.create':'签发访问密钥','token.rotate':'轮换访问密钥','token.revoke':'撤销访问密钥','oidc.login':'单点登录','oidc.denied':'单点登录失败',
  'oidc.provision':'自动创建成员','oidc.bind':'绑定身份','oidc.unbind':'解除绑定',
  'login.denied':'登录失败', login:'登录', logout:'退出登录', bootstrap:'初始化管理员',
  'certificate.import':'导入证书', publish:'发布配置',
}
const { list, loading, failed, refresh } = useList<Entry>(ctx,'/audit')
const query = ref('')
const action = ref('')
const scope = computed(() => !identities ? list.value :
  list.value.filter(row => /^(?:oidc\.|user\.|token\.|login(?:$|\.)|logout$|bootstrap$)/.test(row.action)))
const actions = computed(() => Array.from(new Set(scope.value.map(row => row.action))).sort())
const filtered = computed(() => scope.value.filter(row =>
  (!action.value || row.action===action.value) && matches(query.value, row.actor, row.action, row.detail, labels[row.action] || '')))
const { page, visible } = usePage(query, action)
</script>
<template>
  <div :class="identities ? 'identity-audit' : 'ops-card'">
    <Search v-model="query" placeholder="搜索操作者、动作或详情" :loading="loading" @refresh="refresh">
      <template #filters>
        <select aria-label="筛选动作" v-model="action">
          <option value="">所有动作</option>
          <option v-for="value in actions" :key="value" :value="value">{{ labels[value] || value }}</option>
        </select>
      </template>
    </Search>
    <p v-if="failed" class="ops-failure" role="alert">{{ failed }}</p>
    <div v-if="filtered.length" class="ops-scroll op-mobile-list">
      <table>
        <thead><tr><th>操作时间</th><th>操作者</th><th>动作</th><th>详情</th></tr></thead>
        <tbody>
          <tr v-for="(row,i) in visible(filtered)" :key="i">
            <td class="op-mono" :title="row.createdAt">{{ dateTime(row.createdAt) }}</td>
            <td><strong>{{ row.actor }}</strong></td>
            <td><span class="op-tag" :class="{ warn:/denied|disable|remove|revoke|unbind/.test(row.action) }">{{ labels[row.action] || row.action }}</span>
              <span v-if="labels[row.action]" class="ops-tip op-mono">{{ row.action }}</span></td>
            <td class="op-wrap">{{ row.detail || '—' }}</td>
          </tr>
        </tbody>
      </table>
    </div>
    <div v-else-if="!failed" class="ops-empty">
      <ScrollText/>
      <strong>{{ query || action ? '没有匹配的操作' : loading ? '正在加载记录' : '暂无操作记录' }}</strong>
      <button v-if="query || action" class="op-btn" @click="query='';action=''">重置筛选</button>
      <span v-else>{{ identities ? '此处展示最近的成员、登录和访问密钥管理操作。' : '配置发布和身份管理等操作会记录在此处。' }}</span>
    </div>
    <Pager v-model="page" :count="filtered.length" />
  </div>
  <p class="ops-tip" :class="{inset:identities}">匹配 {{ filtered.length }} 条，共载入 {{ scope.length }} 条{{ identities ? '身份记录' : '记录' }}。时间按浏览器本地时区显示。</p>
</template>

<style scoped>
.inset {padding:13px 18px;border-top:1px solid var(--subline)}
.identity-audit .ops-failure {padding:0 18px 14px}
td .ops-tip {margin-top:3px;font-size:11px}
@media(max-width:680px) {
  .ops-scroll td:first-child {grid-column:1/3;grid-row:3;color:var(--muted)}
  .ops-scroll td:nth-child(2) {grid-column:1;grid-row:1}
  .ops-scroll td:nth-child(3) {grid-column:2;grid-row:1;text-align:right}
  .ops-scroll td:nth-child(4) {grid-column:1/3;grid-row:2}
  .ops-scroll .ops-tip {display:none}
}
</style>
