<script setup lang="ts">
import { computed, ref } from 'vue'
import { ArrowRight, CircleAlert, Eye, EyeOff, KeyRound, LoaderCircle, LockKeyhole, RefreshCw, UserRound } from 'lucide-vue-next'
import type { Context, Session, Status } from './types'
import { ApiError } from './client'
import FirGrove from './FirGrove.vue'

const props = defineProps<{status:Status|null;api:Context['api'];loading:boolean;failure:string}>()
const emit = defineEmits<{authenticated:[session:Session];retry:[]}>()
const username = ref('')
const password = ref('')
const bootstrapToken = ref('')
const reveal = ref(false)
const pending = ref(false)
const error = ref('')
const setup = computed(() => props.status && !props.status.initialized)
const host = location.host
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
    <aside aria-hidden="true">
      <FirGrove/>
      <div class="art-title">
        <div class="signin-brand"><img src="/pine.svg" alt="" width="37" height="37"> GatePine <span>松关</span></div>
      </div>
      <div class="art-host mono"><i/> {{ host }}</div>
    </aside>
    <section>
      <div class="sign-body">
        <div class="signin-brand compact"><img src="/pine.svg" alt="" width="34" height="34"> GatePine <span>松关</span></div>
        <div v-if="loading" class="waiting" role="status"><LoaderCircle class="gp-spin" :size="18"/> 正在连接网关…</div>
        <div v-else-if="!status" role="alert">
          <h1>控制台连接中断</h1>
          <p>{{ failure || '无法获取当前网关状态。' }}</p>
          <button class="btn" @click="emit('retry')"><RefreshCw :size="16"/>重试连接</button>
        </div>
        <form v-else @submit.prevent="submit">
          <h1>{{ setup ? '创建管理员账号' : '登录控制台' }}</h1>
          <p>{{ setup ? '首次使用松关，请为当前实例设置管理员。' : '使用此网关的管理账号登录。' }}</p>
          <label>账号
            <span><UserRound :size="17"/><input v-model.trim="username" name="username" placeholder="输入账号" maxlength="64" autocomplete="username" required spellcheck="false" autocapitalize="none"></span>
          </label>
          <label>密码
            <span><LockKeyhole :size="17"/>
              <input v-model="password" name="password" :type="reveal?'text':'password'" :placeholder="setup ? '至少 12 个字符' : '输入密码'" :autocomplete="setup?'new-password':'current-password'" required>
              <button :aria-label="reveal?'隐藏密码':'显示密码'" :aria-pressed="reveal" type="button" class="icon-btn" @click="reveal=!reveal"><component :is="reveal?EyeOff:Eye" :size="17"/></button>
            </span>
          </label>
          <label v-if="setup && status.requiresBootstrapToken">初始化令牌
            <span><KeyRound :size="17"/><input v-model="bootstrapToken" name="bootstrapToken" type="password" placeholder="GATEPINE_BOOTSTRAP_TOKEN" required autocomplete="off"></span>
            <small>由部署时设置的环境变量提供。未设置时请在网关本机初始化。</small>
          </label>
          <div v-if="error||failure" role="alert" class="login-error"><CircleAlert :size="16"/>{{ error||failure }}</div>
          <button type="submit" class="btn primary sign-submit" :disabled="pending">
            {{ setup ? '创建并登录' : '登录' }} <LoaderCircle v-if="pending" class="gp-spin" :size="17"/><ArrowRight v-else :size="17"/>
          </button>
        </form>
      </div>
      <footer>GatePine <span v-if="status" class="mono">v{{ status.version }}</span></footer>
    </section>
  </main>
</template>

<style scoped>
.sign-in{display:grid;grid-template-columns:minmax(0,1.08fr) minmax(450px,1fr);min-height:100dvh;background:white;padding:18px}
aside{position:relative;overflow:hidden;border-radius:20px;background:#104a3c}
.gp-grove{position:absolute;inset:0;width:100%;height:100%}
.art-title,.art-host{position:absolute;left:7%;color:white}
.art-title{top:6%}
.art-host{bottom:5%;display:flex;align-items:center;gap:10px;font-size:12px;color:#d3ebdf}
.art-host i{width:7px;height:7px;background:#a5dab5;border-radius:50%;box-shadow:0 0 0 4px #9ff9b51a}
.signin-brand{display:flex;align-items:center;gap:11px;font-weight:670;font-size:23px;letter-spacing:-.7px}
.signin-brand img{box-shadow:0 0 0 1px #ecfff933;border-radius:10px}
.signin-brand span{font-size:16px;font-weight:500;letter-spacing:.04em;opacity:.94}
section{display:flex;align-items:center;justify-content:center;position:relative;min-height:calc(100dvh - 36px);padding:58px 32px 90px}
.sign-body{max-width:362px;width:100%}
.compact{display:none}
h1{font-size:28px;letter-spacing:-.03em}
p{color:var(--muted);margin:10px 0 32px}
label{display:block;font-size:13px;margin:20px 0 0;font-weight:560}
label span{position:relative;display:flex;align-items:center;margin-top:7px;color:#798989}
label span>svg{position:absolute;left:14px;pointer-events:none}
label span input{border-radius:9px;height:44px;padding:0 42px;color:var(--text);font-size:14px}
label span button{position:absolute;right:6px}
small{display:block;color:var(--muted);font-weight:400;margin-top:7px;font-size:12px}
.sign-submit{width:100%;height:44px;border-radius:9px;font-size:14px;gap:12px;margin-top:28px}
.waiting,.login-error{display:flex;align-items:center;gap:8px;font-size:13px}
.login-error{margin-top:16px;color:var(--danger)}
footer{position:absolute;bottom:23px;color:var(--muted);font-size:12px;display:flex;gap:8px}
@media(max-width:800px){
  .sign-in{display:block;padding:0}
  aside{height:clamp(145px,25dvh,250px);border-radius:0}
  .art-title{top:12%;left:6%;text-shadow:0 2px 8px #143d39a6}
  aside::after{content:"";position:absolute;inset:0;background:linear-gradient(140deg,#10352f77,transparent 65%)}
  .art-title{z-index:1}
  .art-host{display:none}
  .gp-grove{height:190%;top:-43%}
  section{min-height:0;padding:40px 24px 84px}
  h1{font-size:25px}
  label span input{font-size:16px}
}
@media(max-height:620px) and (max-width:800px){aside{display:none}.compact{display:flex;margin-bottom:24px}}
</style>
