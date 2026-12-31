<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, shallowRef } from 'vue'
import { ArrowRight, CircleAlert, KeyRound, LoaderCircle, RefreshCw, X } from 'lucide-vue-next'
import Starfield from '../../Starfield.vue'
import SiteSummary from './SiteSummary.vue'
import { localTime, sitePath, siteReader, type Visitor } from './site'

const state = shallowRef<Visitor>({phase:'input',message:''})
const field = ref<HTMLInputElement>()
const reader = siteReader(next=>{state.value=next})
function clear() {
  if (field.value) field.value.value=''
  reader.clear()
}
function dismissFailure() {
  if (state.value.phase==='input' && state.value.message) state.value={phase:'input',message:''}
}
function submit() {
  if (!field.value || document.hidden) return
  const value = field.value.value
  field.value.value=''
  void reader.read(value)
}
function visibility() {
  if (document.hidden) clear()
}
function leave() {
  clear()
  if (location.pathname===sitePath && (location.hash || location.search))
    history.replaceState(null,'',sitePath)
}
onMounted(()=>{
  document.addEventListener('visibilitychange',visibility)
  window.addEventListener('pagehide',clear)
  window.addEventListener('hashchange',leave)
  window.addEventListener('popstate',leave)
})
onBeforeUnmount(()=>{
  clear()
  document.removeEventListener('visibilitychange',visibility)
  window.removeEventListener('pagehide',clear)
  window.removeEventListener('hashchange',leave)
  window.removeEventListener('popstate',leave)
})
</script>

<template>
  <main class="visitor">
    <Starfield/>
    <section class="panel" :class="{loaded:state.phase==='ready'}" aria-labelledby="heading">
      <div class="brand"><img src="/pine.svg" alt="" width="34" height="34">GatePine</div>
      <h1 id="heading">临时站点查看</h1>
      <template v-if="state.phase==='input'">
        <label for="temporary">站点凭证</label>
        <div class="credential">
          <KeyRound :size="17"/>
          <input ref="field" id="temporary" type="password" placeholder="粘贴管理员提供的临时凭证"
            autocomplete="off" autocapitalize="none" autocorrect="off" spellcheck="false"
            aria-describedby="hint" maxlength="128" @keydown.enter.prevent="submit"
            @input="dismissFailure">
        </div>
        <p v-if="state.message" role="alert"><CircleAlert :size="15"/>{{ state.message }}</p>
        <button class="btn primary submit" @click="submit">查看站点摘要<ArrowRight :size="16"/></button>
      </template>
      <template v-else-if="state.phase==='pending'">
        <p class="wait" role="status"><LoaderCircle :size="18" class="spin"/>正在读取站点摘要…</p>
        <button class="btn submit" @click="clear">取消查看</button>
      </template>
      <template v-else>
        <SiteSummary :site="state.site"/>
        <div class="actions">
          <span>查看截至 {{ localTime(state.expiresAt) }}</span>
          <button class="btn" @click="clear"><X :size="15"/>清除</button>
          <button class="btn primary" @click="reader.read()"><RefreshCw :size="14"/>刷新摘要</button>
        </div>
      </template>
      <p id="hint">仅限查看一个站点。切换标签页或离开时自动清除。</p>
    </section>
  </main>
</template>

<style scoped>
.visitor{position:relative;isolation:isolate;display:grid;place-items:center;grid-template-columns:minmax(0,1fr);
  min-height:100vh;min-height:100dvh;padding:48px 18px}
.panel{position:relative;width:min(100%,432px);min-width:0;padding:34px 36px 27px;border-radius:22px;
  border:1px solid white;background:linear-gradient(180deg,#f6faff,#fffffff9 35%,white);
  box-shadow:0 30px 80px -19px #194b9d38,0 5px 18px #183b760d,0 0 0 6px #ffffff4a}
.loaded{width:min(100%,604px);padding:26px}
.brand,.credential,.actions,.wait,[role=alert]{display:flex;align-items:center;gap:9px}
.brand{justify-content:center;font-weight:700;font-size:25px;line-height:1.2;letter-spacing:-.7px}
.brand img{border-radius:27%;box-shadow:0 4px 12px #1c5bd733}
h1{font-size:18px;font-weight:600;text-align:center;margin:14px 0 24px}
label{font-size:13px;font-weight:550}
.credential{position:relative;margin-top:6px}
.credential svg{position:absolute;left:13px;pointer-events:none;color:var(--muted)}
.credential input{height:46px;padding:0 12px 0 39px;border-radius:10px}
.submit{width:100%;margin-top:20px;height:44px;border-radius:10px;font-size:14px}
[role=alert]{font-size:13px;color:var(--danger);margin-top:10px}
.wait{color:var(--navy);justify-content:center}
.actions{margin-top:17px;flex-wrap:wrap}
.actions span{margin-right:auto;font-size:12px;color:#425573}
#hint{text-align:center;font-size:12px;color:var(--muted);margin-top:15px;text-wrap:pretty}
@media(max-width:530px){
  .visitor{padding:18px 12px}
  .panel{padding:23px 16px;border-radius:18px}
  .loaded{padding:17px 12px}
  .credential input{font-size:16px}
  .credential input::placeholder{font-size:13px}
  .actions span{flex:1 0 100%;text-align:center}
  .actions button{flex:1;min-height:40px}
  h1{margin:10px 0 16px}
  .brand{font-size:22px}
}
@media(prefers-reduced-motion:no-preference){.spin{animation:turn .85s linear infinite}@keyframes turn{to{transform:rotate(360deg)}}}
</style>
