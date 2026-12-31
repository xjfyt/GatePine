<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, shallowRef, watch } from 'vue'
import {
  Activity, ArrowUpFromLine, BookOpenText, ChevronRight, CircleAlert, CircleCheck, CodeXml, FileClock,
  Globe2, History, Info, LayoutDashboard, LogOut, Menu, Network as NetworkIcon, RefreshCw,
  Route, Server, ShieldCheck, SlidersHorizontal, Undo2, UsersRound, X,
} from 'lucide-vue-next'
import { createClient } from './client'
import type { Config, Context, GatewayMetrics, Identity, Revision, Session, Status } from './types'
import Login from './Login.vue'
import Publish from './Publish.vue'
import Overview from './Overview.vue'
import Network from './pages/Network.vue'
import Ops from './pages/Ops.vue'
import './shell.css'

const groups = [
  { name:'监控', links:[
    {id:'overview',name:'运行概览',icon:LayoutDashboard},
    {id:'logs',name:'访问日志',icon:BookOpenText},
  ]},
  { name:'网关', links:[
    {id:'sites',name:'网站管理',icon:Globe2},
    {id:'services',name:'上游服务',icon:Server},
    {id:'routes',name:'路由规则',icon:Route},
    {id:'listeners',name:'网络监听',icon:NetworkIcon},
    {id:'certificates',name:'域名证书',icon:ShieldCheck},
    {id:'policies',name:'访问策略',icon:SlidersHorizontal},
  ]},
  { name:'系统', links:[
    {id:'releases',name:'发布历史',icon:History},
    {id:'audit',name:'审计记录',icon:FileClock},
    {id:'users',name:'用户与令牌',icon:UsersRound},
  ]},
]
const roles = {admin:'管理员', operator:'运维人员', viewer:'观察者'}
const host = location.host
const status = ref<Status|null>(null)
const loading = ref(true)
const signedIn = ref(false)
const failure = ref('')
const menuOpen = ref(false)
const published = shallowRef<Config>(empty())
const seen = ref('')
const readyAtLoad=ref(true)
const metrics = shallowRef<GatewayMetrics|null>(null)
const metricError = ref('')
const fetching = ref(false)
const publishDialog = ref<InstanceType<typeof Publish>>()
const message = ref<{text:string;type:'info'|'success'|'error'}>()
const client = createClient(() => reset('会话已过期，请重新登录。'))
let toastTimer: number
let interval: number

function empty():Config { return {services:[],listeners:[],routes:[],policies:[],certificates:[]} }
const ctx = reactive<Context>({
  page:'overview', role:'viewer', username:'', revision:0, config:empty(),
  get dirty():boolean {return JSON.stringify(this.config) !== JSON.stringify(published.value)},
  api:client.api, navigate, reload,
  toast(text,type='info'){
    message.value = {text,type}
    clearTimeout(toastTimer)
    toastTimer = window.setTimeout(()=>message.value=undefined,type==='error'?7000:3200)
  },
})
const available = computed(() => groups.map(g=>({...g,links:g.links.filter(l=>l.id!=='users'||ctx.role==='admin')})))
const title = computed(() => available.value.flatMap(g=>g.links).find(l=>l.id===ctx.page)?.name ?? '运行概览')
const monitor = computed(() => ctx.page==='overview'||ctx.page==='logs')
const endpoint = computed(() => {
  if (metricError.value) return '连接中断'
  if (!metrics.value) return '连接中'
  return metrics.value.ready===false ? '尚未就绪' : '运行中'
})
const needsRecovery = computed(()=>(metrics.value?.ready??readyAtLoad.value)===false)
const online = computed(() => endpoint.value==='运行中')
function loadPage(){
  const id = location.hash.slice(1)
  ctx.page = available.value.some(g=>g.links.some(l=>l.id===id)) ? id : 'overview'
  menuOpen.value = false
  window.scrollTo(0,0)
}
function navigate(page:string){
  location.hash = page
  loadPage()
}
watch([title,signedIn],()=>{document.title = (signedIn.value ? title.value : '管理登录') + ' · GatePine 松关'})
function sync(current:Revision) {
  readyAtLoad.value=current.ready!==false
  published.value = current.config
  ctx.config = structuredClone(current.config)
  ctx.revision = current.revision
}
async function reload() { sync(await ctx.api<Revision>('/config')) }
function applied(current:Revision) {
  sync(current)
  ctx.toast('配置已发布，当前版本 v'+current.revision,'success')
  void refresh()
}
function reset(problem='') {
  client.identify()
  signedIn.value = false
  menuOpen.value = false
  message.value = undefined
  failure.value = problem
  metrics.value = null
  metricError.value = ''
  seen.value = ''
  ctx.username = ''
  ctx.role = 'viewer'
  sync({config:empty(),revision:0})
}
async function logout(){
  if (ctx.dirty && !window.confirm('退出后会丢失当前草案，确定退出吗？')) return
  try {
    await ctx.api('/logout','POST')
    reset()
  } catch { reset('已退出本地会话，无法确认服务器会话是否已注销。') }
}
async function ready(id:Identity) {
  await reload()
  ctx.username=id.username
  ctx.role=id.role
  signedIn.value=true
  loadPage()
  void refresh()
}
async function authenticated(data:Session) {
  client.identify(data)
  loading.value = true
  if (status.value) status.value.initialized = true
  try { await ready(data) }
  catch(e){ reset((e as Error).message) }
  finally{loading.value = false}
}
async function start(){
  loading.value=true
  failure.value=''
  try {
    status.value = await ctx.api<Status>('/status')
    if (!status.value.initialized) client.identify()
    if (client.hasSession()) await ready(await ctx.api<Identity>('/me'))
  } catch (e) { reset((e as Error).message) }
  finally {loading.value=false}
}
async function refresh() {
  if (fetching.value || !signedIn.value || document.hidden) return
  fetching.value=true
  try {
    metrics.value=await ctx.api<GatewayMetrics>('/metrics')
    seen.value=new Date().toLocaleTimeString('zh-CN',{hour12:false})
    metricError.value=''
  } catch(e) {metricError.value=(e as Error).message}
  finally {fetching.value=false}
}
function beforeLeave(e:BeforeUnloadEvent){
  if (signedIn.value && ctx.dirty) {
    e.preventDefault()
    e.returnValue=true
  }
}
function closeMenu(e:KeyboardEvent){if(e.key==='Escape')menuOpen.value=false}
onMounted(()=>{
  void start()
  interval=window.setInterval(refresh,5000)
  window.addEventListener('hashchange',loadPage)
  window.addEventListener('keydown',closeMenu)
  window.addEventListener('beforeunload',beforeLeave)
  document.addEventListener('visibilitychange',refresh)
})
onUnmounted(()=>{
  clearInterval(interval)
  clearTimeout(toastTimer)
  window.removeEventListener('hashchange',loadPage)
  window.removeEventListener('keydown',closeMenu)
  window.removeEventListener('beforeunload',beforeLeave)
  document.removeEventListener('visibilitychange',refresh)
})
</script>

<template>
  <Login v-if="!signedIn" :api="ctx.api" :status="status" :loading="loading" :failure="failure" @retry="start" @authenticated="authenticated"/>
  <div v-else class="gp-shell" :class="{'gp-mobile-open':menuOpen}">
    <button v-if="menuOpen" class="gp-scrim" aria-label="收起导航" @click="menuOpen=false"/>
    <aside class="gp-sidebar" id="gp-sidebar">
      <div class="gp-brand"><img width="33" height="33" alt="" src="/pine.svg">GatePine <small>松关</small>
        <button class="icon-btn gp-mobile" aria-label="收起导航" @click="menuOpen=false"><X :size="18"/></button>
      </div>
      <nav aria-label="主导航">
        <section v-for="g in available" :key="g.name">
          <h2>{{ g.name }}</h2>
          <a v-for="link in g.links" :key="link.id" :href="'#'+link.id" :aria-current="ctx.page===link.id?'page':undefined" @click="menuOpen=false">
            <component :is="link.icon" :size="17"/>
            {{ link.name }}
            <span class="gp-count" v-if="['listeners','services','routes'].includes(link.id)">{{ ctx.config[link.id as keyof Config].length }}</span>
          </a>
        </section>
      </nav>
      <div class="gp-profile">
        <span class="gp-avatar">{{ ctx.username[0]?.toUpperCase() }}</span>
        <div><b :title="ctx.username">{{ ctx.username }}</b><small>{{ roles[ctx.role] }}</small></div>
        <button class="icon-btn" title="退出登录" aria-label="退出登录" @click="logout"><LogOut :size="16"/></button>
      </div>
    </aside>
    <div class="gp-workspace">
      <header class="gp-top">
        <button class="icon-btn gp-mobile" aria-label="打开导航" :aria-expanded="menuOpen" aria-controls="gp-sidebar" @click="menuOpen=true"><Menu :size="20"/></button>
        <div class="gp-crumb"><span>{{ host }}</span><ChevronRight :size="14"/>{{ title }}</div>
        <span class="spacer"/>
        <a class="gp-revision" href="#releases" :title="'配置版本 v'+ctx.revision"><History :size="14"/>v{{ ctx.revision }}</a>
        <button class="icon-btn" title="导入或导出配置" aria-label="配置文件" @click="publishDialog?.show('file')"><CodeXml :size="17"/></button>
        <button v-if="ctx.dirty" class="icon-btn" title="放弃草案" aria-label="放弃草案" @click="publishDialog?.show('discard')"><Undo2 :size="16"/></button>
        <button v-if="ctx.role!=='viewer'" class="btn gp-apply" :class="{primary:ctx.dirty||needsRecovery}" :disabled="!ctx.dirty&&!needsRecovery" @click="publishDialog?.show('preview')">
          <ArrowUpFromLine :size="15"/>预览发布
        </button>
        <span v-else class="badge">只读</span>
      </header>
      <main class="gp-main">
        <div v-if="needsRecovery" role="alert" class="gp-editing failed"><CircleAlert :size="16"/>网关未就绪。请检查端口占用、证书与静态目录，修复后重新发布配置。</div>
        <div v-if="ctx.dirty" class="gp-editing"><Info :size="15"/>当前编辑的是未发布草案。离开控制台前请发布或导出。</div>
        <div class="gp-heading">
          <h1>{{ title }}</h1>
          <span v-if="ctx.page==='overview'" class="gp-health" :class="{online}"><i/>{{ endpoint }}</span>
          <span class="spacer"/>
          <template v-if="monitor">
            <small v-if="seen">更新于 {{ seen }}</small>
            <button class="btn small" aria-label="刷新指标" :disabled="fetching" @click="refresh"><RefreshCw :size="14" :class="{'gp-spin':fetching}"/>刷新</button>
          </template>
        </div>
        <Overview v-if="monitor" :key="ctx.page" :ctx="ctx" :metrics="metrics" :published="published" :pending="fetching" :error="metricError" @refresh="refresh"/>
        <Network v-else-if="['sites','routes','services','listeners'].includes(ctx.page)" :key="ctx.page" :ctx="ctx"/>
        <Ops v-else :key="ctx.page" :ctx="ctx"/>
      </main>
      <footer class="gp-foot"><span class="mono">GatePine v{{ status?.version }}</span><span><Activity :size="14"/> {{ endpoint }}</span></footer>
    </div>
    <Publish ref="publishDialog" :ctx="ctx" @published="applied"/>
    <Transition>
      <div v-if="message" role="status" class="gp-toast" :class="message.type">
        <CircleCheck v-if="message.type==='success'" :size="18"/><CircleAlert v-else-if="message.type==='error'" :size="18"/><Info v-else :size="18"/>
        {{ message.text }} <button class="icon-btn" aria-label="关闭提示" @click="message=undefined"><X :size="15"/></button>
      </div>
    </Transition>
  </div>
</template>
