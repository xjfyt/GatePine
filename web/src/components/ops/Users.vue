<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { Plus, Users, KeyRound, Pencil, Trash2, Copy, Ban, Check } from 'lucide-vue-next'
import Pager from './Pager.vue'
import type { Context, Role } from '../../types'
import Dialog from './Dialog.vue'
import Search from './Search.vue'
import { usePage, dateTime, matches, message, roles, useList } from './shared'

interface Account { username: string; role: Role; disabled: boolean }
interface Credential { id: string; name: string; owner: string; role: Role; createdAt: string; expiresAt?: string }
type Mode = 'add'|'edit'|'delete'|'token'|'revoke'|'created'|null
const { ctx } = defineProps<{ ctx: Context }>()
const accounts = useList<Account>(ctx,'/users')
const tokens = useList<Credential>(ctx,'/tokens')
const tab = ref<'users'|'tokens'>('users')
const people = computed(() => tab.value === 'users')
const current = computed(() => people.value ? accounts : tokens)
const problem = computed(() => current.value.failed.value)
const loading = computed(() => current.value.loading.value)
const query = ref('')
watch(tab, () => query.value = '')
const users = computed(() => accounts.list.value.filter(u => matches(query.value, u.username, roles[u.role])))
const keys = computed(() => tokens.list.value.filter(t => matches(query.value, t.name, t.owner, roles[t.role])))
const texts = {
  add: ['创建账号', '创建账号'], edit: ['编辑账号', '保存更改'], delete: ['删除账号','永久删除'],
  token: ['创建服务令牌', '创建令牌'], revoke: ['撤销服务令牌','确认撤销'], created: ['令牌已生成',''],
}
const instructions = {
  admin: '可管理网关配置和证书，人员与令牌管理仅限管理员登录会话。',
  operator: '可编辑、发布和回滚网关配置。',
  viewer: '仅读取配置和监控数据，无法发布或回滚。',
}
const mode = ref<Mode>(null)
const name = ref('')
const userRole = ref<Role>('viewer')
const disabled = ref(false)
const pwd = ref('')
const repeat = ref('')
const tokenId = ref('')
const secret = ref('')
const copied = ref(false)
const error = ref('')
const busy = ref(false)
const self = computed(() => mode.value === 'edit' && name.value === ctx.username)

function open(next: Mode, data?: Account | Credential) {
  mode.value = next
  name.value = !data ? '' : 'username' in data ? data.username : data.name
  tokenId.value = data && 'id' in data ? data.id : ''
  userRole.value = data?.role ?? 'viewer'
  disabled.value = data && 'disabled' in data ? data.disabled : false
  error.value = pwd.value = repeat.value = secret.value = ''
  copied.value = false
}
async function copyToken() {
  try {
    await navigator.clipboard.writeText(secret.value)
    copied.value = true
  } catch {
    error.value = '浏览器未允许写入剪贴板，请手动复制。'
  }
}
async function handle() {
  if (busy.value || !mode.value || !name.value.trim()) return
  error.value = ''
  busy.value = true
  try {
    const key = encodeURIComponent(name.value)
    if (mode.value === 'delete') {
      await ctx.api('/users/'+key,'DELETE')
      ctx.toast('账号及其凭据已删除','success')
    } else if (mode.value === 'revoke') {
      await ctx.api('/tokens/'+encodeURIComponent(tokenId.value),'DELETE')
      ctx.toast('服务令牌已撤销','success')
    } else if (mode.value === 'token') {
      const saved = await ctx.api<{token:string}>('/tokens','POST',{ name: name.value, role: userRole.value })
      mode.value = 'created'
      secret.value = saved.token
      await tokens.refresh()
      return
    } else if (mode.value === 'add' || mode.value === 'edit') {
      if (!/^[a-zA-Z0-9_.-]{1,64}$/.test(name.value) || ['.', '..'].includes(name.value)) {
        throw new Error('请输入有效的账号名称，支持英文字母、数字、点、下划线和短横线。')
      }
      if (mode.value === 'add' && accounts.list.value.some(user => user.username === name.value)) throw new Error('同名账号已存在。')
      if (pwd.value !== repeat.value) throw new Error('两次输入的密码不一致。')
      if ((mode.value === 'add' || pwd.value) && [...pwd.value].length < 12) throw new Error('密码至少需要 12 个字符。')
      const changedSelf = self.value && !!pwd.value
      await ctx.api('/users/'+key,'PUT',{
        role: userRole.value, disabled: disabled.value, password: pwd.value || undefined, createOnly: mode.value === 'add',
      })
      ctx.toast(changedSelf ? '密码已更新，请重新登录。' : '账号已保存','success')
    }
    open(null)
    await Promise.all([accounts.refresh(), tokens.refresh()])
  } catch (err) {
    error.value = message(err)
  } finally {
    busy.value = false
  }
}
const { page, visible } = usePage(query, tab)
</script>
<template>
  <div class="ops-card">
    <div class="op-tabs">
      <button :aria-pressed="people" @click="tab='users'"><Users :size="15"/>本地账号<span>{{ accounts.list.value.length }}</span></button>
      <button :aria-pressed="!people" @click="tab='tokens'"><KeyRound :size="15"/>服务令牌<span>{{ tokens.list.value.length }}</span></button>
    </div>
    <Search v-model="query" :placeholder="people ? '搜索账号或角色' : '搜索令牌、创建人或角色'"
      :loading="loading" @refresh="current.refresh()">
      <button class="op-btn primary" :disabled="loading || !!problem" @click="open(people?'add':'token')">
        <Plus :size="15"/>{{ people ? '创建账号' : '创建令牌' }}
      </button>
    </Search>
    <p class="ops-failure" role="alert" v-if="problem">{{ problem }}</p>
    <div v-else-if="people && users.length" class="ops-scroll">
      <table>
        <thead><tr><th>账号</th><th>管理角色</th><th>状态</th><th>操作</th></tr></thead>
        <tbody>
          <tr v-for="u in visible(users)" :key="u.username">
            <td><div class="op-actions">
              <span class="op-avatar">{{ u.username[0]?.toUpperCase() }}</span>
              <strong>{{ u.username }}</strong>
              <span v-if="u.username===ctx.username" class="op-tag">我</span>
            </div></td>
            <td>{{ roles[u.role] }}</td>
            <td><span class="op-tag" :class="u.disabled ? '' : 'good'">{{ u.disabled ? '已停用' : '已启用' }}</span></td>
            <td><div class="op-actions">
              <button class="op-btn compact" @click="open('edit',u)"><Pencil :size="13"/>编辑</button>
              <button class="op-icon danger" :disabled="u.username===ctx.username" :aria-label="'删除 '+u.username" title="删除账号" @click="open('delete',u)"><Trash2 :size="15"/></button>
            </div></td>
          </tr>
        </tbody>
      </table>
    </div>
    <div v-else-if="!people && keys.length" class="ops-scroll">
      <table>
        <thead><tr><th>令牌名称</th><th>角色</th><th>创建人</th><th>创建时间</th><th>到期时间</th><th>操作</th></tr></thead>
        <tbody>
          <tr v-for="token in visible(keys)" :key="token.id">
            <td><strong class="op-title"><KeyRound :size="14"/>{{ token.name }}</strong></td>
            <td>{{ roles[token.role] }}</td><td>{{ token.owner }}</td>
            <td class="op-mono">{{ dateTime(token.createdAt) }}</td>
            <td class="op-mono">{{ dateTime(token.expiresAt) }}</td>
            <td><button class="op-btn compact danger" @click="open('revoke',token)"><Ban :size="13"/>撤销</button></td>
          </tr>
        </tbody>
      </table>
    </div>
    <div v-else class="ops-empty">
      <Users v-if="people"/><KeyRound v-else/>
      <strong>{{ loading ? '正在加载' : query ? '没有匹配的结果' : people ? '暂无账号' : '暂无有效的服务令牌' }}</strong>
      <button v-if="query" class="op-btn" @click="query=''">清空搜索</button>
      <span v-else-if="!people">为自动化部署签发独立凭据，并按用途分配权限。</span>
    </div>
    <Pager v-model="page" :count="people ? users.length : keys.length" />
  </div>
  <p class="ops-tip">{{ people ? '账号变更保存后立即生效。请至少保留一名可用管理员。' : '令牌有效期为 90 天，仅用于管理 API。撤销后需为使用方重新配置凭据。' }}</p>
  <Dialog v-if="mode" :title="texts[mode][0]" :submit="texts[mode][1]" :busy="busy" :error="error"
    :danger="mode==='delete' || mode==='revoke'" @close="open(null)" @submit="handle">
    <template v-if="mode==='created'">
      <p>请安全保存 <strong>{{ name }}</strong> 的令牌。关闭后无法再次查看。</p>
      <label>管理 API 令牌<textarea rows="3" class="op-mono" readonly spellcheck="false" :value="secret" @focus="($event.target as HTMLTextAreaElement).select()"/></label>
      <button type="button" class="op-btn" @click="copyToken">
        <Check v-if="copied" :size="15"/><Copy v-else :size="15"/>{{ copied ? '已复制' : '复制令牌' }}
      </button>
    </template>
    <p v-else-if="mode==='delete'">账号 <strong>{{ name }}</strong> 及其所有会话和服务令牌都将被删除。此操作无法撤销。</p>
    <p v-else-if="mode==='revoke'">使用 <strong>{{ name }}</strong> 的自动化任务将失去访问权限。确认立即撤销该令牌？</p>
    <template v-else>
      <label>{{ mode==='token' ? '令牌名称' : '账号名称' }}
        <input v-model.trim="name" required :disabled="mode==='edit'" maxlength="64" :placeholder="mode==='token' ? '例如 站点部署' : '字母、数字、点、下划线或短横线'"/>
      </label>
      <label>角色
        <select v-model="userRole" :disabled="self"><option v-for="(title, role) in roles" :key="role" :value="role">{{ title }}</option></select>
        <span class="ops-tip">{{ instructions[userRole] }}</span>
      </label>
      <template v-if="mode!=='token'">
        <div class="ops-grid">
          <label>{{ mode==='edit' ? '重置密码' : '初始密码' }}
            <input type="password" v-model="pwd" :required="mode==='add'" autocomplete="new-password" minlength="12" maxlength="256" :placeholder="mode==='edit' ? '留空保持原密码' : '至少 12 个字符'"/>
          </label>
          <label>确认密码<input type="password" v-model="repeat" :required="!!pwd" autocomplete="new-password" maxlength="256"/></label>
        </div>
        <label v-if="mode==='edit' && !self" class="op-check"><input type="checkbox" v-model="disabled"/>停用此账号</label>
        <p v-if="mode==='edit'" class="ops-tip">修改角色、状态或密码将注销该账号的所有会话，并撤销其签发的服务令牌。</p>
      </template>
      <p v-else class="ops-tip">有效期为 90 天。请仅授予任务所需的权限。</p>
    </template>
  </Dialog>
</template>
