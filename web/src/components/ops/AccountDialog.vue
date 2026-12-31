<script setup lang="ts">
import { computed, ref } from 'vue'
import { ArrowRight, CircleAlert, Fingerprint, Link2, ShieldCheck, UserRound, UserRoundPlus } from 'lucide-vue-next'
import type { Context } from '../../types'
import Dialog from './Dialog.vue'
import { message, roles } from './shared'
import { descriptions, type Account, type Provider, type UserAction } from './identity'

const { ctx, account, action, provider, all } = defineProps<{
  ctx:Context; account:Account; action:UserAction; provider?:Provider; all:Account[]
}>()
const emit = defineEmits<{ close: []; saved: [] }>()
const creating = action === 'add'
const toggling = action === 'toggle'
const enable = toggling && account.disabled
const self = !creating && account.username === ctx.username
const name = ref(account.username)
const role = ref(account.role)
const pwd = ref('')
const repeat = ref('')
const binding = ref<'keep'|'set'|'remove'>('keep')
const subject = ref('')
const busy = ref(false)
const error = ref('')
const resetSessions = computed(() => !!pwd.value || role.value !== account.role || binding.value !== 'keep')
const requiresPassword = computed(() => creating ? binding.value !== 'set' :
  binding.value === 'remove' && account.hasPassword === false)
const title = creating ? '创建账号' : action === 'delete' ? '删除账号' : toggling ? enable ? '启用账号' : '停用账号' : '编辑账号'
const submit = action === 'edit' ? '保存更改' : action === 'delete' ? '永久删除' : title

function validate() {
  if (self && resetSessions.value && ctx.dirty) {
    throw new Error('此操作需要重新登录，请先发布或导出当前草案。')
  }
  if (!/^[a-zA-Z0-9_.-]{1,64}$/.test(name.value) || ['.', '..'].includes(name.value)) {
    throw new Error('账号限 1–64 位字母、数字、点、下划线和短横线。')
  }
  if (creating && all.some(u => u.username === name.value)) throw new Error('同名账号已存在。')
  if (pwd.value !== repeat.value) throw new Error('两次输入的密码不一致。')
  if ((requiresPassword.value || pwd.value) && [...pwd.value].length < 12) throw new Error('密码至少需要 12 个字符。')
  if (binding.value === 'set') {
    if (!provider) throw new Error('当前网关未设置单点登录。')
    if (!/^[\x20-\x7e]{1,255}$/.test(subject.value) || subject.value.trim() !== subject.value) {
      throw new Error('Subject 限 1–255 位可打印 ASCII 字符，首尾不可有空格。')
    }
    if (all.some(u => u.username !== name.value && provider.issuer === u.oidcIssuer && u.oidcSubject === subject.value)) {
      throw new Error('该外部身份已绑定其他账号，请核对身份提供方与 Subject。')
    }
  }
}
async function save() {
  if (busy.value) return
  busy.value = true
  error.value = ''
  try {
    const localAdmin = (u: Account) => u.role === 'admin' && u.hasPassword !== false && !u.disabled
    const removingAdmin = action === 'delete' || toggling || role.value !== 'admin'
    if (localAdmin(account) && removingAdmin && !all.some(u => u.username !== name.value && localAdmin(u))) {
      throw new Error('请先为另一位启用本地密码的成员赋予管理员权限。')
    }
    const path = '/users/'+encodeURIComponent(name.value)
    if (action === 'delete') {
      await ctx.api(path,'DELETE')
      ctx.toast('账号及其凭据已删除','success')
    } else {
      validate()
      // Omitting the field is essential when an issuer has changed or OIDC was disabled.
      const change = binding.value === 'keep' ? {} : { oidcSubject: binding.value === 'set' ? subject.value : '' }
      await ctx.api(path,'PUT',{
        role:role.value, createOnly:creating,
        ...(toggling ? {disabled:!account.disabled} : {}),
        ...(pwd.value ? { password:pwd.value } : {}), ...change,
      })
      ctx.toast(self && resetSessions.value ? '身份已更新，请重新登录。' : toggling ? (enable ? '账号已启用' : '账号已停用') : '账号已保存','success')
    }
    emit('saved')
  } catch (err) {
    error.value = message(err)
  } finally {
    busy.value = false
  }
}
</script>
<template>
  <Dialog :title="title" :icon="creating?UserRoundPlus:UserRound" :submit="submit" :busy="busy" :error="error"
    :danger="action==='delete' || (toggling && !enable)" @close="emit('close')" @submit="save">
    <p v-if="action==='delete'">账号 <strong>{{ name }}</strong> 及其所有会话、SSO 绑定与访问密钥都将删除。此操作无法撤销。</p>
    <template v-else-if="toggling">
      <div class="member-state"><span class="op-avatar">{{ name[0]?.toUpperCase() }}</span>
        <b>{{ name }}</b><span class="op-tag">{{ roles[role] }}</span></div>
      <p>{{ enable ? '启用后，成员可按原角色重新登录。已撤销的访问密钥不会恢复。' : '停用后，该账号无法再通过本地密码或单点登录访问网关。已有会话与访问密钥会立即失效。' }}</p>
      <p class="ops-tip">此操作立即生效，并写入审计记录。</p>
    </template>
    <template v-else>
      <div class="ops-grid">
        <label>账号名称<input v-model.trim="name" required :autofocus="creating" :disabled="!creating" maxlength="64" spellcheck="false" placeholder="例如 release-bot"/></label>
        <label>管理角色<select v-model="role" :disabled="self">
          <option v-for="(label, key) in roles" :key="key" :value="key">{{ label }}</option>
        </select></label>
      </div>
      <div class="role-note">
        <ShieldCheck :size="16"/><div>
          <strong v-if="!creating && account.role!==role">{{ roles[account.role] }} <ArrowRight :size="13"/> {{ roles[role] }}</strong>
          <span>{{ descriptions[role] }}</span>
        </div>
      </div>
      <fieldset v-if="provider || account.oidcSubject">
        <legend><Fingerprint :size="15"/> 单点登录 · OIDC</legend>
        <div v-if="account.oidcSubject" class="binding">
          <span>已绑定发行方</span><code>{{ account.oidcIssuer }}</code>
          <span>Subject</span><code>{{ account.oidcSubject }}</code>
        </div>
        <div class="binding-choice">
          <button type="button" :aria-pressed="binding==='keep'" @click="binding='keep'">{{ account.oidcSubject ? '保留绑定' : '本地密码' }}</button>
          <button v-if="provider" type="button" :aria-pressed="binding==='set'" @click="binding='set'">
            <Link2 :size="14"/>{{ account.oidcSubject ? '更换绑定' : '绑定 SSO' }}
          </button>
          <button v-if="account.oidcSubject" type="button" :aria-pressed="binding==='remove'" @click="binding='remove'">解除绑定</button>
        </div>
        <label v-if="binding==='set' && provider">外部身份 Subject
          <span class="ops-tip">{{ provider.label }} · {{ provider.issuer }}</span>
          <input v-model="subject" required spellcheck="false" autocomplete="off" maxlength="255" placeholder="填写身份提供方签发的 sub，区分大小写"/>
          <span class="ops-tip">请核对该账号在此应用中的 sub。绑定后，外部身份将获得所选角色的权限。</span>
        </label>
        <p v-if="binding==='remove'" class="ops-tip">解除后只能使用本地密码登录。{{ requiresPassword ? '请在下方设置新密码。' : '' }}</p>
        <p v-else-if="binding==='keep' && account.oidcSubject && (!provider || provider.issuer!==account.oidcIssuer)" class="ops-tip">
          当前网关无法使用原身份提供方。保存其他设置时会保留原绑定。
        </p>
      </fieldset>
      <div class="ops-grid">
        <label>{{ creating ? '初始密码' : account.hasPassword===false ? '设置本地密码' : '重置密码' }}
          <input type="password" v-model="pwd" :required="requiresPassword" autocomplete="new-password" minlength="12" maxlength="256" :placeholder="requiresPassword ? '至少 12 个字符' : '可选，至少 12 个字符'"/>
        </label>
        <label>确认密码<input type="password" v-model="repeat" :required="!!pwd" autocomplete="new-password" maxlength="256"
          placeholder="再次输入密码" :aria-invalid="!!repeat && pwd!==repeat"/></label>
      </div>
      <p v-if="repeat && pwd!==repeat" class="ops-failure" role="status">两次输入的密码不一致。</p>
      <p v-if="creating && binding==='set'" class="ops-tip">密码留空时，只能通过单点登录访问此账号。</p>
      <p v-if="!creating && resetSessions" class="op-warning"><CircleAlert :size="16"/>
        <span>变更将注销该账号的所有会话，并撤销其签发的访问密钥。{{ self ? '你需要重新登录。' : '' }}</span>
      </p>
    </template>
  </Dialog>
</template>
<style scoped>
.role-note,.op-warning,.member-state {display:flex;gap:9px;align-items:flex-start;padding:11px 13px;border-radius:9px;background:var(--soft);color:var(--navy);font-size:13px}
.member-state {align-items:center;flex-wrap:wrap}
.member-state .op-avatar {background:white}
.role-note svg,.op-warning svg {margin-top:2px}
.role-note strong {display:flex;align-items:center;gap:6px;margin-bottom:4px}
.op-warning {background:#fff6e9;color:#93510c}
fieldset {display:grid;gap:12px;min-width:0;border:1px solid var(--line);padding:13px 15px 15px;margin:0;border-radius:10px}
legend {padding:0 6px;font-weight:580;font-size:13px}
legend svg {vertical-align:-3px;color:var(--blue)}
.binding {display:grid;grid-template-columns:max-content minmax(0,1fr);gap:4px 10px;font-size:12px;color:var(--muted)}
.binding code {color:var(--text);overflow-wrap:anywhere;white-space:pre-wrap}
.binding-choice {display:flex;flex-wrap:wrap;gap:4px;padding:4px;border-radius:8px;background:var(--bg)}
.binding-choice button {flex:auto;padding:7px;color:var(--muted);font-size:13px;border:1px solid transparent;border-radius:6px}
.binding-choice button[aria-pressed=true] {background:white;box-shadow:var(--shadow);border-color:var(--line);color:var(--blue);font-weight:600}
</style>
