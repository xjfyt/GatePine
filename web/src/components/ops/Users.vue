<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { Plus, Users, Pencil, Trash2, ShieldCheck, Fingerprint, ScrollText, Power, LockKeyhole } from 'lucide-vue-next'
import Pager from './Pager.vue'
import type { Context, Role } from '../../types'
import Search from './Search.vue'
import Audit from './Audit.vue'
import AccountDialog from './AccountDialog.vue'
import RoleMatrix from './RoleMatrix.vue'
import { usePage, matches, roles, useList } from './shared'
import { method, type Account, type Provider, type UserAction } from './identity'

const { ctx } = defineProps<{ ctx: Context }>()
const accounts = useList<Account>(ctx,'/users')
const provider = ref<Provider>()
const fetching = ref(false)
const unavailable = ref(false)
const tab = ref<'users'|'roles'|'audit'>('users')
const people = computed(() => tab.value === 'users')
const problem = accounts.failed
const loading = computed(() => accounts.loading.value || fetching.value)
const query = ref('')
const filter = ref<Role|''>('')
const state = ref('')
const editor = ref<{ action: UserAction; account: Account }>()
const empty: Account = { username:'',role:'viewer',disabled:false }
const bound = computed(() => accounts.list.value.filter(user => user.oidcSubject).length)
const filterRole = (item:Account) => !filter.value || item.role===filter.value
const users = computed(() => accounts.list.value.filter(u => filterRole(u) &&
  (!state.value || (state.value==='disabled' ? u.disabled : state.value==='enabled' ? !u.disabled : !!u.oidcSubject)) &&
  matches(query.value, u.username, roles[u.role], u.oidcIssuer ?? '', method(u,provider.value).label)))
const filtered = computed(() => !!(query.value || filter.value || state.value))
const { page, visible } = usePage(query, tab, filter, state)
function clear() { query.value = filter.value = state.value = '' }
watch(tab,clear,{flush:'sync'})
function showMembers(role: Role) {
  tab.value='users'
  filter.value=role
}
async function loadProvider() {
  fetching.value = true
  try {
    provider.value = (await ctx.api<{oidc?:Provider}>('/status')).oidc
    unavailable.value = false
  } catch {
    unavailable.value = true
    provider.value = undefined
  } finally { fetching.value = false }
}
void loadProvider()
function refresh() {
  void accounts.refresh()
  void loadProvider()
}
function saved() {
  editor.value = undefined
  void accounts.refresh()
}
</script>
<template>
  <div class="ops-card">
    <div class="op-tabs" aria-label="身份管理">
      <button :aria-pressed="people" @click="tab='users'"><Users :size="15"/>成员账号<span>{{ accounts.list.value.length }}</span></button>
      <button :aria-pressed="tab==='roles'" @click="tab='roles'"><ShieldCheck :size="15"/>角色权限</button>
      <button :aria-pressed="tab==='audit'" @click="tab='audit'"><ScrollText :size="15"/>身份审计</button>
    </div>
    <RoleMatrix v-if="tab==='roles'" :accounts="accounts.list.value" @members="showMembers" />
    <Audit v-else-if="tab==='audit'" :ctx="ctx" identities />
    <template v-else>
      <div class="provider">
        <div class="provider-logo"><Fingerprint :size="21"/></div>
        <div class="provider-copy">
          <strong>{{ provider?.label || '单点登录' }}</strong>
          <span v-if="provider" class="op-tag good">OIDC 已配置</span>
          <span v-else class="op-tag">{{ fetching?'正在读取':unavailable?'状态未知':'未配置' }}</span>
          <p class="ops-tip">{{ provider ? provider.issuer : fetching ? '正在读取身份提供方。' : unavailable ? '无法获取身份提供方信息。请刷新后再试。' : '在网关主机配置 OIDC 身份提供方后，可为成员绑定外部账号。' }}</p>
        </div>
        <div class="count" v-if="provider || bound"><b>{{ bound }}</b> 已绑定</div>
      </div>
      <Search v-model="query" placeholder="搜索账号、角色或身份来源"
        :loading="loading" @refresh="refresh">
        <template #filters>
          <select v-model="filter" aria-label="筛选角色">
            <option value="">全部角色</option>
            <option v-for="(title, role) in roles" :key="role" :value="role">{{ title }}</option>
          </select>
          <select v-model="state" aria-label="筛选状态">
            <option value="">所有状态</option><option value="enabled">已启用</option>
            <option value="disabled">已停用</option><option value="sso">已绑定 SSO</option>
          </select>
        </template>
        <button class="op-btn primary" :disabled="loading || !!problem" @click="editor={action:'add',account:empty}"><Plus :size="15"/>创建账号</button>
      </Search>
      <p class="ops-failure" role="alert" v-if="problem">{{ problem }}</p>
      <div v-else-if="users.length" class="ops-scroll op-mobile-list member-list">
        <table>
          <thead><tr><th>成员</th><th>管理角色</th><th>登录方式</th><th>状态</th><th>操作</th></tr></thead>
          <tbody>
            <tr v-for="u in visible(users)" :key="u.username">
              <td><div class="op-actions">
                <span class="op-avatar">{{ u.username[0]?.toUpperCase() }}</span>
                <strong>{{ u.username }}</strong>
                <span v-if="u.username===ctx.username" class="op-tag">我</span>
              </div></td>
              <td><span class="role" :class="u.role">{{ roles[u.role] }}</span></td>
              <td><div class="op-actions identity" :class="{warn:method(u,provider).warning}" :title="u.oidcIssuer">
                <Fingerprint v-if="u.oidcSubject" :size="15"/><LockKeyhole v-else :size="14"/>{{ method(u,provider).label }}
              </div></td>
              <td><span class="op-tag" :class="u.disabled?'warn':'good'">{{ u.disabled ? '已停用' : '已启用' }}</span></td>
              <td><div class="op-actions">
                <button class="op-btn compact" @click="editor={action:'edit',account:u}"><Pencil :size="13"/>编辑</button>
                <button class="op-btn compact" :disabled="u.username===ctx.username" @click="editor={action:'toggle',account:u}">
                  <Power :size="13"/>{{ u.disabled?'启用':'停用' }}
                </button>
                <button class="op-icon danger" :disabled="u.username===ctx.username" :aria-label="'删除 '+u.username" title="删除账号" @click="editor={action:'delete',account:u}"><Trash2 :size="15"/></button>
              </div></td>
            </tr>
          </tbody>
        </table>
      </div>
      <div v-else class="ops-empty">
        <Users/>
        <strong>{{ loading ? '正在加载' : filtered ? '没有匹配的结果' : '暂无账号' }}</strong>
        <button v-if="filtered" class="op-btn" @click="clear">重置筛选</button>
      </div>
      <Pager v-model="page" :count="users.length" />
    </template>
  </div>
  <p v-if="people" class="ops-tip">账号变更保存后立即生效。请至少保留一名启用本地密码的管理员。</p>
  <AccountDialog v-if="editor" :ctx="ctx" v-bind="editor" :all="accounts.list.value" :provider="provider" @close="editor=undefined" @saved="saved" />
</template>

<style scoped>
.provider {display:flex;align-items:center;gap:12px;margin:18px 18px 0;padding:14px 16px;color:var(--navy);border:1px solid #dce8fd;border-radius:10px;background:linear-gradient(105deg,var(--soft),var(--hover))}
.provider-logo {display:grid;place-items:center;width:38px;height:38px;border-radius:10px;background:var(--panel);border:1px solid #d8e5fc;box-shadow:var(--shadow);color:var(--blue);flex-shrink:0}
.provider-copy {min-width:0;overflow-wrap:anywhere}
.provider-copy strong {margin-right:8px}
.provider .op-tag {font-size:11px;vertical-align:1px;background:white}
.count {display:flex;align-items:center;gap:7px;flex-shrink:0;margin-left:auto;font-size:12px}
.count b {font-size:20px;font-weight:550}
.role {padding:4px 8px;border-radius:6px;color:var(--muted);background:var(--bg);font-size:12px;font-weight:550}
.role.admin {color:var(--blue);background:var(--soft)}
.role.operator {color:#6449bd;background:#f3f0ff}
.identity {color:var(--muted);font-size:12px}
.identity.warn {color:#945c0c}
@media (max-width:720px) {
  .op-tabs {grid-template-columns:repeat(3,minmax(0,1fr))}
  .op-tabs button {gap:4px}
  .op-tabs button span {display:none}
  .provider {padding:12px;margin:12px 12px 0;gap:9px}
  .provider-logo {display:none}
  .provider-copy .ops-tip {font-size:11px}
  .count {display:none}
  .ops-tools .op-btn.primary {width:100%}
  .ops-scroll td:first-child {font-size:14px}
  .ops-scroll td .op-avatar {flex:none}
  .member-list td:nth-child(3) {grid-column:1/3;grid-row:2;padding-right:72px}
  .member-list td:first-child {grid-column:1/3}
  .member-list td:nth-child(2) {grid-column:1/3;grid-row:2;justify-self:end}
  .member-list td:nth-child(4) {grid-column:1;grid-row:3}
  .member-list td:last-child {grid-column:2;grid-row:3}
  .member-list td:last-child .op-actions {justify-content:flex-end}
}
@media(max-width:365px){
  .op-tabs button svg {display:none}
  .member-list td:last-child {grid-column:1/3;grid-row:4}
  .member-list td:last-child .op-actions {justify-content:flex-start}
}
</style>
