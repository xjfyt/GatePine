<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { Check, CodeXml, Info, KeyRound, LockKeyhole, ShieldCheck, TextSelect } from 'lucide-vue-next'
import type { Context, Role } from '../../types'
import Dialog from './Dialog.vue'
import { dateTime, message, roles } from './shared'
import { levels, permissions, permitted, purposes, scopeName, type Purpose, type Scope, type Task } from './AccessKeyModel'

const { ctx, task } = defineProps<{ctx: Context; task: Task}>()
const emit = defineEmits<{close: []; changed: []}>()
const { action } = task
const item = 'key' in task ? task.key : undefined
const labels = {
  new:['新建访问密钥','创建密钥'], revoke:['撤销访问密钥','确认撤销'],
  rotate:['轮换访问密钥','确认轮换'], details:['密钥详情',''], help:['调用管理 API',''],
}
const name = ref('')
const kind = ref<Purpose>('mcp')
const role = ref<Role>('viewer')
const ttlDays = ref(30)
const scopes = ref<Scope[]>(['metrics:read'])
const busy = ref(false)
const error = ref('')
const secret = ref('')
const output = ref<HTMLTextAreaElement>()
const title = computed(() => secret.value ? '请保存访问密钥' : labels[action][0])
const validity = computed(()=>Number.isInteger(ttlDays.value) && ttlDays.value>0 && ttlDays.value<=90 ?
  '预计 '+dateTime(new Date(Date.now()+ttlDays.value*86400000).toISOString(),true)+' 到期' : '有效期为 1 至 90 天')
watch(role, value => { scopes.value = scopes.value.filter(scope => permitted(value,scope)) })
onBeforeUnmount(() => { secret.value = '' })

async function save() {
  if (busy.value || secret.value) return
  error.value = ''
  busy.value = true
  try {
    if (action === 'new') {
      if (!name.value.trim()) throw new Error('请填写密钥名称。')
      if (!scopes.value.length) throw new Error('请至少选择一项权限。')
      const result = await ctx.api<{token:string}>('/tokens','POST',{
        name:name.value.trim(), role:role.value, ttlDays:ttlDays.value, kind:kind.value, scopes:scopes.value,
      })
      secret.value = result.token
    } else if (item && action === 'rotate') {
      const result = await ctx.api<{token:string}>('/tokens/'+encodeURIComponent(item.id)+'/rotate','POST',{})
      secret.value = result.token
    } else if (item && action === 'revoke') {
      await ctx.api('/tokens/'+encodeURIComponent(item.id),'DELETE')
      ctx.toast('已撤销访问密钥','success')
      emit('close')
    } else return
    emit('changed')
  } catch (err) {
    error.value = message(err)
  } finally {
    busy.value = false
  }
}
</script>
<template>
  <Dialog :key="title" :icon="action==='help'?CodeXml:KeyRound" :title="title" :submit="secret ? '' : labels[action][1]" :busy="busy" :error="error"
    :danger="action==='revoke'" @close="emit('close')" @submit="save">
    <template v-if="secret">
      <p>请将 <strong>{{ item?.name ?? name }}</strong> 的密钥保存到调用方的安全存储。关闭后将无法再次查看。</p>
      <textarea ref="output" autocomplete="off" class="op-mono" aria-label="访问密钥" spellcheck="false" readonly rows="3" :value="secret"
        @focus="output?.select()" />
      <div class="select-key">
        <p class="ops-tip">请勿将密钥粘贴到聊天、提示词或代码中。</p>
        <button type="button" class="op-btn" @click="output?.select()"><TextSelect :size="15"/>选中密钥</button>
      </div>
    </template>
    <template v-else-if="action==='new'">
      <div class="fields">
        <label>密钥名称<input v-model="name" required maxlength="64" placeholder="例如 production-monitor" autofocus :disabled="busy"/></label>
        <label>用途<select v-model="kind" aria-label="用途" :disabled="busy">
          <option v-for="(label,value) in purposes" :key="value" :value="value">{{ label }}</option>
        </select></label>
        <label>角色<select v-model="role" aria-label="角色" :disabled="busy">
          <option v-for="level in levels" :key="level" :value="level">{{ roles[level] }}</option>
        </select></label>
        <label>有效天数<input v-model.number="ttlDays" required type="number" title="有效期为 1 到 90 天" min="1" max="90" step="1" placeholder="1–90" :disabled="busy" /></label>
      </div>
      <div class="duration" role="group" aria-label="快捷有效期">
        <button v-for="days in [7,30,90]" type="button" :key="days" :aria-pressed="ttlDays===days"
          :disabled="busy" @click="ttlDays=days">{{ days }} 天</button>
        <span class="ops-tip" aria-live="polite">{{ validity }}</span>
      </div>
      <fieldset :disabled="busy">
        <legend>授权范围 <span>{{ scopes.length }} 项已选</span></legend>
        <label v-for="p in permissions" :key="p.id" class="op-check"
          :class="{locked:!permitted(role,p.id),selected:scopes.includes(p.id)}">
          <input v-model="scopes" type="checkbox" :value="p.id" :aria-label="p.label" :disabled="!permitted(role,p.id)" />
          <span>{{ p.label }}<small class="ops-tip">{{ p.help }}</small></span>
          <code v-if="permitted(role,p.id)" class="op-mono">{{ p.id }}</code>
          <small v-else class="ops-tip"><LockKeyhole :size="12"/>需{{ roles[p.role] }}角色</small>
        </label>
      </fieldset>
      <p class="notice"><ShieldCheck :size="16"/>只授予已勾选的权限。访问密钥无法管理成员和其他密钥。</p>
    </template>
    <template v-else-if="action==='help'">
      <div>
        <h3>为每个调用方单独签发</h3>
        <p>用途标签方便区分 MCP、Skill 和自动化任务。调用方需要自行接入 GatePine 的 HTTP 管理 API。</p>
      </div>
      <div>
        <h3>用请求头传递密钥</h3>
        <p>将密钥存入本地环境变量 <code>GATEPINE_ACCESS_KEY</code>。通过受信任的 HTTPS 管理地址调用，先用下方示例核对身份。</p>
        <pre>curl https://gateway.example.com/admin/v1/me \
  -H "Authorization: Bearer $GATEPINE_ACCESS_KEY"</pre>
      </div>
      <p class="notice"><Info :size="16"/>换用新密钥前，可先创建独立密钥，等客户端切换成功再撤销旧密钥。</p>
    </template>
    <template v-else-if="item">
      <div class="identity">
        <strong>{{ item.name }}</strong><span class="op-tag">{{ purposes[item.kind] }} · {{ roles[item.role] }}</span>
      </div>
      <dl>
        <dt>密钥 ID</dt><dd class="op-mono">{{ item.id }}</dd>
        <dt>创建人</dt><dd>{{ item.owner }}</dd>
        <template v-if="action==='details'">
          <dt>创建时间</dt><dd>{{ dateTime(item.createdAt) }}</dd>
          <dt>最近使用</dt><dd>{{ item.lastUsedAt ? dateTime(item.lastUsedAt) : '暂无记录' }}</dd>
          <dt>认证成功</dt><dd>{{ item.useCount.toLocaleString() }} 次</dd>
        </template>
        <dt>到期时间</dt><dd>{{ dateTime(item.expiresAt) }}</dd>
      </dl>
      <p v-if="action==='revoke'">撤销后，所有使用此密钥的客户端将立即失去访问权限。此操作无法撤销。</p>
      <p v-else-if="action==='rotate'">轮换后，旧密钥立即失效，使用统计清零。新密钥沿用原 ID、授权范围和到期时间。请及时更新调用方。</p>
      <template v-else>
        <div>
          <h3>授权范围</h3>
          <div class="granted" v-for="scope in item.scopes" :key="scope">
            <Check :size="15"/>{{ scopeName(scope) }}<code class="op-mono">{{ scope }}</code>
          </div>
        </div>
        <p class="notice"><Info :size="16"/>密钥 ID 用于定位审计记录。认证成功次数包含身份查询，轮换后重新计数。</p>
      </template>
    </template>
  </Dialog>
</template>
<style scoped>
.fields {display:grid; grid-template-columns:minmax(0,1.45fr) minmax(0,1fr);gap:14px}
.duration {display:flex;align-items:center;gap:6px;flex-wrap:wrap;margin-top:-6px}
.duration button {background:var(--bg);color:var(--muted);font-size:12px;padding:4px 10px;border-radius:6px}
.duration button:hover,.duration button[aria-pressed=true] {background:var(--soft);color:var(--blue)}
.duration span {margin-left:auto}
fieldset {min-width:0;border:0;padding:0;margin:0;display:grid;gap:5px}
legend {font-size:13px;font-weight:550;margin-bottom:7px;padding:0}
legend span {font-size:12px;margin-left:5px;color:var(--blue)}
label.op-check {cursor:pointer;border:1px solid var(--subline);border-radius:8px;padding:8px 10px}
label.op-check:has(input:enabled):hover {border-color:#b4caf1}
label.op-check.selected {background:var(--hover);border-color:#c8dbff;color:var(--navy)}
label.op-check.locked {cursor:default;background:#fafbfd;color:var(--muted)}
label.op-check>input {flex:none}
label.op-check>small,code.op-mono {margin-left:auto;text-align:right;color:var(--muted)}
label.op-check>small {display:flex;align-items:center;gap:4px;flex-shrink:0}
code.op-mono {font-size:11.5px}
.select-key,.identity,.notice,.granted {display:flex;align-items:center;gap:10px;justify-content:space-between}
.notice {align-items:flex-start;justify-content:flex-start;padding:10px 12px;color:var(--navy);background:var(--soft);border-radius:8px;font-size:12px}
.notice svg {margin-top:1px}
pre {margin:12px 0 0;padding:14px;background:#f5f8fd;border:1px solid var(--line);border-radius:8px;font-size:12px;white-space:pre-wrap;user-select:all}
textarea.op-mono {font-size:13px;word-break:break-all;resize:none;user-select:all}
dl {display:grid;grid-template-columns:auto minmax(0,1fr);gap:8px 16px;margin:0;font-size:13px}
dd {margin:0}
dt {color:var(--muted)}
h3 {font-size:14px;margin-bottom:5px}
h3+p {font-size:13px;line-height:1.75;color:var(--muted)}
.granted {justify-content:flex-start;font-size:13px;padding:8px 0;border-bottom:1px solid var(--subline)}
.granted svg {color:var(--blue)}
@media(max-width:510px) {
  label.op-check>code {display:none}
  label.op-check>small {flex-shrink:1;min-width:4em}
  .fields {grid-template-columns:minmax(0,1fr) minmax(0,.76fr);gap:10px}
}
@media(max-width:390px) {
  .duration span {margin-left:0}
  label.op-check>small svg {display:none}
}
@media print {textarea.op-mono {display:none}}
</style>
