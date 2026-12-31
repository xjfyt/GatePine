<script setup lang="ts">
import { computed, ref } from 'vue'
import { ArrowRight, CircleAlert, Eye, EyeOff, KeyRound, LoaderCircle, LockKeyhole, RefreshCw, ShieldCheck, UserRound } from 'lucide-vue-next'
import type { Context, Session, Status } from './types'
import { ApiError } from './client'
import Starfield from './Starfield.vue'

const props = defineProps<{status:Status|null;api:Context['api'];loading:boolean;failure:string}>()
const emit = defineEmits<{authenticated:[session:Session];retry:[]}>()
const username = ref('')
const password = ref('')
const bootstrapToken = ref('')
const reveal = ref(false)
const pending = ref(false)
const error = ref('')
const setup = computed(() => props.status && !props.status.initialized)
const sso = computed(() => props.status?.initialized && props.status.oidc)
function signInWithProvider() {
  if (!sso.value || pending.value) return
  try {
    const url = new URL(sso.value.loginUrl,location.origin)
    if (url.origin !== location.origin || !url.pathname.startsWith('/admin/v1/oidc/')) throw new Error()
    location.assign(url.href)
  } catch { error.value='单点登录地址无效，请联系管理员。' }
}
async function submit() {
  if (pending.value || !props.status) return
  error.value = ''
  if (setup.value && [...password.value].length < 12) {
    error.value = '管理员密码需要至少 12 个字符。'
    return
  }
  pending.value = true
  const fields = {username:username.value.trim(), password:password.value, bootstrapToken:bootstrapToken.value}
  try {
    const credentials = await props.api<Session>(setup.value ? '/bootstrap' : '/login','POST',fields)
    password.value = bootstrapToken.value = ''
    emit('authenticated', credentials)
  } catch (e) {
    if (e instanceof ApiError && e.status === 409 && setup.value) emit('retry')
    error.value = (e as Error).message
  } finally { pending.value = false }
}
</script>

<template>
  <main class="sign-in">
    <Starfield/>
    <section>
      <div class="brand"><img src="/pine.svg" alt="" width="36" height="36">GatePine</div>
      <div v-if="loading" class="waiting" role="status"><LoaderCircle class="gp-spin" :size="18"/> 正在连接网关…</div>
      <div v-else-if="!status" role="alert" class="waiting offline">
        <h1>控制台连接中断</h1>
        <p>{{ failure || '无法获取当前网关状态。' }}</p>
        <button class="btn" @click="emit('retry')"><RefreshCw :size="16"/>重试连接</button>
      </div>
      <form v-else @submit.prevent="submit">
        <h1>{{ setup ? '创建管理员账号' : '登录控制台' }}</h1>
        <label for="username">账号</label>
        <div class="field">
          <UserRound :size="17"/>
          <input id="username" v-model.trim="username" name="username" placeholder="输入账号" maxlength="64" autocomplete="username" required spellcheck="false" autocapitalize="none">
        </div>
        <label for="password">密码</label>
        <div class="field">
          <LockKeyhole :size="17"/>
          <input id="password" v-model="password" name="password" :type="reveal?'text':'password'" :placeholder="setup ? '至少 12 个字符' : '输入密码'" :autocomplete="setup?'new-password':'current-password'" required>
          <button :aria-label="reveal?'隐藏密码':'显示密码'" :aria-pressed="reveal" type="button" class="icon-btn" @click="reveal=!reveal"><component :is="reveal?EyeOff:Eye" :size="17"/></button>
        </div>
        <template v-if="setup && status.requiresBootstrapToken">
          <label for="bootstrapToken">初始化令牌</label>
          <div class="field">
            <KeyRound :size="17"/>
            <input id="bootstrapToken" v-model="bootstrapToken" name="bootstrapToken" type="password" placeholder="GATEPINE_BOOTSTRAP_TOKEN" required autocomplete="off">
          </div>
          <small>令牌由部署时设置的环境变量提供。未设置时请在网关本机初始化。</small>
        </template>
        <div v-if="error||failure" role="alert" class="login-error"><CircleAlert :size="16"/>{{ error||failure }}</div>
        <button type="submit" class="btn primary sign-submit" :disabled="pending">
          {{ setup ? '创建并登录' : '登录' }} <LoaderCircle v-if="pending" class="gp-spin" :size="17"/><ArrowRight v-else :size="17"/>
        </button>
        <template v-if="sso">
          <div class="divider">或</div>
          <button class="btn sign-sso" type="button" :disabled="pending" @click="signInWithProvider">
            <ShieldCheck :size="17"/>{{ sso.label && !sso.label.includes('登录') ? '使用 ' + sso.label + ' 登录' : sso.label || '单点登录' }}
          </button>
        </template>
      </form>
    </section>
    <footer>GatePine <span v-if="status">v{{ status.version }}</span></footer>
  </main>
</template>

<style scoped>
.sign-in{isolation:isolate;position:relative;display:grid;justify-items:center;align-items:center;min-height:100vh;min-height:100dvh;padding:60px 18px}
section{position:relative;width:min(100%,420px);min-width:0;border:1px solid white;padding:36px 40px 40px;border-radius:22px;background:#fffffffa;box-shadow:0 24px 70px -16px #184ca72b,0 5px 16px #19397709,0 0 0 1px #517ad215}
.brand{display:flex;align-items:center;justify-content:center;gap:10px;font-weight:700;font-size:26px;line-height:1.2;letter-spacing:-.95px;color:#102344}
.brand img{border-radius:10px;box-shadow:0 3px 9px #1c5bd72e}
h1{font-size:18px;font-weight:550;letter-spacing:.015em;text-align:center;margin:18px 0 27px}
label{display:block;font-size:13px;margin:18px 0 0;font-weight:550;color:#2b3a58}
.field{position:relative;display:flex;align-items:center;margin-top:7px;color:#798ba9}
.field>svg{position:absolute;left:14px;pointer-events:none}
.field input{border-radius:9px;height:44px;padding:0 42px;color:var(--text);font-size:14px;box-shadow:0 1px 3px #20499608}
.field button{position:absolute;right:6px}
.field:focus-within>svg{color:var(--blue)}
small{display:block;color:var(--muted);font-weight:400;margin-top:7px;font-size:12px}
.sign-submit,.sign-sso{width:100%;min-height:44px;border-radius:9px;font-size:14px;gap:10px;white-space:normal;overflow-wrap:anywhere}
.sign-submit{margin-top:27px;background:linear-gradient(180deg,#326dec,#245bda);border-color:#2156cf;box-shadow:inset 0 1px #ffffff35,0 3px 7px #1745ad20}
.divider{display:flex;align-items:center;gap:15px;margin:16px 0;color:var(--muted);font-size:12px}
.divider::before,.divider::after{content:'';height:1px;flex:1;background:var(--subline)}
.waiting,.login-error{display:flex;align-items:center;gap:8px;font-size:13px}
.waiting{justify-content:center;min-height:170px;color:var(--muted)}
.offline{flex-direction:column;gap:14px}.offline h1{margin:16px 0 0}
.login-error{margin-top:16px;color:var(--danger);overflow-wrap:anywhere}
footer{position:absolute;bottom:23px;color:#456399;font-size:12px;display:flex;gap:6px;letter-spacing:.015em}
@media(max-width:520px){
  section{padding:30px 24px;border-radius:18px}
  .field input{font-size:16px}
  footer{bottom:18px}
}
</style>
