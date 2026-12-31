<script setup lang="ts">
import { type Component, type AsyncComponentLoader, computed, defineAsyncComponent, h, nextTick, onMounted, onUnmounted, provide, reactive, ref, shallowRef, watch } from 'vue'
import {
  Activity, ArrowUpFromLine, BookOpenText, ChevronRight, CircleAlert, CircleCheck, CodeXml, FileClock,
  Globe2, History, Info, KeyRound, LayoutDashboard, LogOut, Menu, Network as NetworkIcon, RefreshCw,
  Route, Search, Server, ShieldCheck, SlidersHorizontal, Undo2, UsersRound, X, CornerDownLeft,
  BrainCircuit, ChevronDown, PanelLeftClose, PanelLeftOpen, SearchX, ArrowUp, ArrowDown,
} from 'lucide-vue-next'
import { ApiError, createClient } from './client'
import { createRequestNavigation, requestNavigation } from './components/overview/requestFocus'
import type { Config, Context, GatewayMetrics, Revision, Session, Status } from './types'
import { ownsDraft, pauseDraft, reconcileDraft, type DraftIdentity, type PausedDraft } from './components/ops/DraftRecovery'
import DraftConflict from './components/ops/DraftConflict.vue'
import Login from './Login.vue'
import Publish from './Publish.vue'
import './shell.css'

// Keep export, preview, and recovery available even if a deploy replaces a
// lazily loaded page. Reloading automatically would discard the current draft.
function page<T extends Component>(name:string, loader:AsyncComponentLoader<T>) {
  return defineAsyncComponent<T>({
    loader,
    loadingComponent:{ render:()=>h('p',{class:'muted',role:'status'},`正在加载${name}…`) },
    errorComponent:{ render:()=>h('p',{class:'gp-editing failed',role:'alert'},
      `无法加载${name}。请先导出未发布的草案，再刷新页面。`) },
  })
}
const Overview = page('运行数据', () => import('./Overview.vue'))
const Network = page('网关配置', () => import('./pages/Network.vue'))
const Ops = page('管理页面', () => import('./pages/Ops.vue'))
const AiGateway = page('AI 网关', () => import('./pages/AiGateway.vue'))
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
    {id:'ai',name:'AI 网关',icon:BrainCircuit},
  ]},
  { name:'系统', links:[
    {id:'releases',name:'发布历史',icon:History},
    {id:'audit',name:'审计记录',icon:FileClock},
    {id:'users',name:'用户与权限',icon:UsersRound,adminOnly:true},
    {id:'keys',name:'访问密钥',icon:KeyRound,adminOnly:true},
  ]},
]
const roles = {admin:'管理员', operator:'运维人员', viewer:'观察者'}
const host = location.host
const status = ref<Status|null>(null)
const loading = ref(true)
const signedIn = ref(false)
const failure = ref('')
const menuOpen = ref(false)
const narrowScreen = matchMedia('(max-width: 900px)')
const openMenuButton = ref<HTMLButtonElement>()
const closeMenuButton = ref<HTMLButtonElement>()
const heading = ref<HTMLElement>()
const compact = ref(sessionStorage.getItem('gatepine.compact')==='1')
const compactHint = ref<{label:string;top:number}>()
const cadence = [5,15,30,60]
const previousCadence = Number(sessionStorage.getItem('gatepine.refresh'))
const refreshSeconds = ref(cadence.includes(previousCadence) ? previousCadence : cadence[0])
const launcher = ref<HTMLDialogElement>()
const searchBox = ref<HTMLInputElement>()
const keyword = ref('')
const selected = ref(0)
const shortcut = /Mac|iPhone|iPad/.test(navigator.platform) ? '⌘ K' : 'Ctrl K'
const published = shallowRef<Config>(empty())
const seen = ref('')
const readyAtLoad=ref(true)
const metrics = shallowRef<GatewayMetrics|null>(null)
const metricError = ref('')
const fetching = ref(false)
const publishDialog = ref<InstanceType<typeof Publish>>()
const message = ref<{text:string;type:'info'|'success'|'error'}>()
const paused = shallowRef<PausedDraft>()
const reviewing = shallowRef<{kind:'file'|'edit';draft:PausedDraft}>()
const merge = computed(()=>reviewing.value ?? (paused.value ? {kind:'restore' as const,draft:paused.value} : undefined))
const client = createClient(expire)
let toastTimer: number
let interval: number
let sessionEpoch = 0
let loggingOut = false

function empty():Config { return {services:[],listeners:[],routes:[],policies:[],certificates:[]} }
const ctx = reactive<Context>({
  page:'overview', role:'viewer', username:'', revision:0, config:empty(),
  get dirty():boolean {return dirty.value},
  api:client.api, navigate, reload, sync,
  toast(text,type='info'){
    message.value = {text,type}
    clearTimeout(toastTimer)
    toastTimer = window.setTimeout(()=>message.value=undefined,type==='error'?7000:3200)
  },
})
// Compare only on edits and publication, not every time the metrics refresh.
const dirty = computed(() => JSON.stringify(ctx.config) !== JSON.stringify(published.value))
const counts = computed<Record<string,number>>(() => ({
  listeners:ctx.config.listeners.length, services:ctx.config.services.length, routes:ctx.config.routes.length,
}))
const aliases:Record<string,string> = {
  overview:'统计 仪表盘 dashboard 流量 性能', logs:'请求 日志 log',
  sites:'站点 域名 静态页面 html', listeners:'端口 四层 tcp udp tls', services:'反向代理 节点 upstream 负载均衡',
  routes:'重写 重定向 转发 试算 proxy', certificates:'自动续期 https ssl tls',
  policies:'跨域 限流 白名单 黑名单 cors 插件 外部认证 计量 业务调用方 TPM plugin', ai:'llm 推理 模型 供应商 token',
  releases:'版本 回滚 恢复', users:'角色 账号 账户 单点登录 sso oidc', keys:'令牌 mcp skill token',
}
const available = computed(() => groups.map(g=>({...g,links:g.links.filter(l=>!l.adminOnly||ctx.role==='admin')})))
const title = computed(() => available.value.flatMap(g=>g.links).find(l=>l.id===ctx.page)?.name ?? '运行概览')
const shortcuts = computed(() => {
  const words = keyword.value.trim().toLowerCase().split(/\s+/)
  return available.value.flatMap(group=>group.links.map(link=>({...link,group:group.name})))
    .filter(link=>{
      const terms = [link.name,link.group,link.id,aliases[link.id]].join(' ').toLowerCase()
      return words.every(word=>terms.includes(word))
    })
})
watch(keyword,()=>{
  selected.value=0
  launcher.value?.querySelector('#gp-matches')?.scrollTo(0,0)
})
watch(compact,value=>{
  compactHint.value=undefined
  sessionStorage.setItem('gatepine.compact',value?'1':'0')
})
watch(menuOpen,open=>{
  if (open) closeMenuButton.value?.focus()
  else if (narrowScreen.matches) openMenuButton.value?.focus()
},{flush:'post'})
function closeMenu(){menuOpen.value=false;compactHint.value=undefined}
function hint(event:Event,label:string){
  if (narrowScreen.matches || !compact.value) return
  const {top,height} = (event.currentTarget as HTMLElement).getBoundingClientRect()
  compactHint.value={label,top:top+height/2}
}
async function openLauncher(){
  keyword.value=''
  selected.value=0
  closeMenu()
  await nextTick()
  launcher.value?.showModal()
  launcher.value?.querySelector('#gp-matches')?.scrollTo(0,0)
  searchBox.value?.focus()
}
function jumpTo(index:number){
  const link=shortcuts.value[index]
  if (!link) return
  launcher.value?.close()
  navigate(link.id)
}
async function move(delta:number){
  const count=shortcuts.value.length
  if (!count) return
  selected.value=(selected.value+delta+count)%count
  await nextTick()
  launcher.value?.querySelector('[aria-selected=true]')?.scrollIntoView({block:'nearest'})
}
const monitor = computed(() => ctx.page==='overview'||ctx.page==='logs')
const needsRecovery = computed(()=>(metrics.value?.ready??readyAtLoad.value)===false)
const endpoint = computed(() => {
  if (metricError.value) return '连接中断'
  if (!metrics.value) return '连接中'
  return needsRecovery.value ? '尚未就绪' : '运行中'
})
const online = computed(() => endpoint.value==='运行中')
const requests = createRequestNavigation(() => navigate('logs'), refresh)
provide(requestNavigation, requests)
function loadPage(){
  const id = location.hash.slice(1)
  ctx.page = available.value.some(g=>g.links.some(l=>l.id===id)) ? id : 'overview'
  if (ctx.page !== 'logs') requests.clear()
  closeMenu()
  launcher.value?.close()
  window.scrollTo(0,0)
}
function navigate(page:string){
  // Changing the hash already schedules loadPage. Running it twice could
  // close a command palette that was reopened on the destination page.
  if (location.hash === '#' + page) loadPage()
  else location.hash = page
}
watch([title,signedIn],()=>{document.title = (signedIn.value ? title.value : '管理登录') + ' · GatePine'})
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
function openMerge(copy?:PausedDraft) {
  const draft = copy || pauseDraft(location.origin,ctx,{revision:ctx.revision,config:published.value},ctx.config)
  if (!draft || !ownsDraft(draft,location.origin,ctx)) return
  if (copy ? ctx.dirty : !ctx.dirty) return
  reviewing.value = {kind:copy?'file':'edit',draft}
}
function finishMerge(current:Revision,config?:Config) {
  const state = merge.value
  if (!state || !ownsDraft(state.draft,location.origin,ctx)) return
  const unchanged = state.kind==='edit'
    ? ctx.revision===state.draft.revision && JSON.stringify(ctx.config)===state.draft.content
    : !ctx.dirty
  if (config && !unchanged) {
    ctx.toast('本地草案已变化，请重新比较。','error')
  } else if (config) {
    sync(current)
    ctx.config = config
    ctx.toast(ctx.dirty ? '合并已保存到草案。请重新预览发布。' : '所选内容与线上配置一致。','success')
  } else if (state.kind==='restore' && unchanged) sync(current)
  reviewing.value = paused.value = undefined
}
function expire() {
  if (loggingOut) { reset(); return }
  if (signedIn.value && ctx.dirty) {
    paused.value = pauseDraft(location.origin, ctx, {revision:ctx.revision,config:published.value}, ctx.config)
  }
  reset(paused.value
    ? '会话已过期。请在当前页面使用原账号重新登录以恢复草案，刷新或跳转会丢失草案。'
    : '会话已过期，请重新登录。')
}
function reset(problem='') {
  sessionEpoch++
  requests.clear()
  reviewing.value=undefined
  loggingOut=false
  fetching.value=false
  client.identify()
  signedIn.value = false
  menuOpen.value = false
  message.value = undefined
  failure.value = problem
  metrics.value = null
  metricError.value = ''
  seen.value = ''
  ctx.username = ''
  ctx.draftOwnerId = undefined
  ctx.role = 'viewer'
  sync({config:empty(),revision:0})
}
async function logout(){
  if (loggingOut) return
  if ((ctx.dirty || paused.value) && !window.confirm('退出后会丢失当前草案，确定退出吗？')) return
  // A simultaneous 401 must not revive a deliberately discarded draft, nor
  // may a delayed logout response clear a newer login.
  loggingOut=true
  paused.value=undefined
  const epoch=sessionEpoch
  try {
    await ctx.api('/logout','POST')
    if (epoch===sessionEpoch) reset()
  } catch {
    if (epoch===sessionEpoch) reset('已退出本地会话，无法确认服务器会话是否已注销。')
  }
}
async function ready() {
  const id = await ctx.api<DraftIdentity>('/me')
  if (paused.value && !ownsDraft(paused.value, location.origin, id)) paused.value = undefined
  await reload()
  ctx.username=id.username
  ctx.role=id.role
  ctx.draftOwnerId=id.draftOwnerId
  if (paused.value) {
    const action = reconcileDraft(paused.value, { revision:ctx.revision, config:published.value })
    if (action === 'restore') {
      ctx.config = JSON.parse(paused.value.content)
      ctx.toast('已恢复未发布的草案。请核对改动后再发布。', 'success')
    } else if (action === 'published') {
      ctx.toast('当前配置已包含草案中的改动。', 'success')
    }
    if (action !== 'conflict') paused.value = undefined
  }
  signedIn.value=true
  loadPage()
  void refresh()
}
async function authenticated(data:Session) {
  if (paused.value && (paused.value.username !== data.username || paused.value.role !== data.role)) {
    paused.value = undefined
  }
  client.identify(data)
  loading.value = true
  if (status.value && !status.value.initialized) {
    // A newly initialized instance now advertises its SSO provider.
    status.value.initialized = true
    const updated = await ctx.api<Status>('/status').catch(()=>null)
    if (updated) status.value=updated
  }
  try { await ready() }
  catch(e){ reset((e as Error).message) }
  finally{loading.value = false}
}
async function start(){
  loading.value=true
  failure.value=''
  const { hash } = location
  const callback = hash==='#oidc' || hash==='#oidc-error'
  if (callback) client.identify()
  try {
    status.value = await ctx.api<Status>('/status')
    if (callback) {
      if (hash==='#oidc-error' || !status.value.initialized || !status.value.oidc) {
        failure.value='单点登录未完成，请重新登录或联系管理员。'
        return
      }
      const session = await ctx.api<Session>('/oidc/exchange','POST',{})
      if (!session.token) throw new Error()
      await authenticated(session)
    } else if (!status.value.initialized) client.identify()
    else if (client.hasSession()) await ready()
  } catch (e) {
    reset(callback ? '单点登录验证失败，请返回登录页重新发起。' : (e as Error).message)
  } finally {
    if (callback) history.replaceState(null,'',location.pathname)
    loading.value=false
  }
}
async function refresh() {
  if (fetching.value || !signedIn.value || document.hidden) return
  const epoch=sessionEpoch
  fetching.value=true
  try {
    const data=await ctx.api<GatewayMetrics>('/metrics')
    if (epoch!==sessionEpoch) return
    metrics.value=data
    seen.value=new Date().toLocaleTimeString('zh-CN',{hour12:false})
    metricError.value=''
  } catch(e) {
    if (epoch!==sessionEpoch) return
    // A forbidden read also invalidates paused logs and open diagnostics.
    // Keep the previous sample for transient network failures only.
    if (e instanceof ApiError && (e.status===401 || e.status===403)) metrics.value=null
    metricError.value=(e as Error).message
  }
  finally {if (epoch===sessionEpoch) fetching.value=false}
}
function scheduleRefresh(){
  clearInterval(interval)
  interval=window.setInterval(refresh,refreshSeconds.value*1000)
}
watch(refreshSeconds,seconds=>{
  scheduleRefresh()
  sessionStorage.setItem('gatepine.refresh',String(seconds))
})
function beforeLeave(e:BeforeUnloadEvent){
  if (merge.value || (signedIn.value && ctx.dirty)) {
    e.preventDefault()
    e.returnValue=true
  }
}
function onKey(e:KeyboardEvent){
  if(e.key==='Escape') closeMenu()
  if((e.metaKey||e.ctrlKey) && e.key.toLowerCase()==='k' && signedIn.value && !document.querySelector('dialog[open]')){
    e.preventDefault()
    void openLauncher()
  }
}
onMounted(()=>{
  void start()
  scheduleRefresh()
  narrowScreen.addEventListener('change',closeMenu)
  window.addEventListener('hashchange',loadPage)
  window.addEventListener('keydown',onKey)
  window.addEventListener('beforeunload',beforeLeave)
  document.addEventListener('visibilitychange',refresh)
})
onUnmounted(()=>{
  clearInterval(interval)
  clearTimeout(toastTimer)
  narrowScreen.removeEventListener('change',closeMenu)
  window.removeEventListener('hashchange',loadPage)
  window.removeEventListener('keydown',onKey)
  window.removeEventListener('beforeunload',beforeLeave)
  document.removeEventListener('visibilitychange',refresh)
})
</script>

<template>
  <Login v-if="!signedIn" :api="ctx.api" :status="status" :loading="loading" :failure="failure" @retry="start" @authenticated="authenticated"/>
  <div v-else class="gp-shell" :class="{'gp-mobile-open':menuOpen,'gp-compact':compact}">
    <button v-if="!menuOpen" class="gp-skip" @click="heading?.focus()">跳到主要内容</button>
    <div v-if="menuOpen" class="gp-scrim" aria-hidden="true" @click="closeMenu"/>
    <aside class="gp-sidebar" id="gp-sidebar">
      <div class="gp-brand">
        <a href="#overview" aria-label="GatePine 首页" @click="closeMenu">
          <img width="32" height="32" alt="" src="/pine.svg"><span>GatePine</span>
        </a>
        <button ref="closeMenuButton" class="icon-btn gp-mobile" aria-label="收起导航" @click="closeMenu"><X :size="18"/></button>
      </div>
      <button class="gp-find" aria-label="快速导航" :title="'快速导航 · '+shortcut" aria-haspopup="dialog" @click="openLauncher">
        <Search :size="16"/><span>快速导航</span><kbd>{{ shortcut }}</kbd>
      </button>
      <nav aria-label="主导航" @scroll="compactHint=undefined">
        <section v-for="g in available" :key="g.name">
          <h2>{{ g.name }}</h2>
          <a v-for="link in g.links" :key="link.id" :href="'#'+link.id" :aria-label="link.name"
            :aria-current="ctx.page===link.id?'page':undefined" @click="closeMenu"
            @pointerenter="hint($event,link.name)" @pointerleave="compactHint=undefined"
            @focus="hint($event,link.name)" @blur="compactHint=undefined">
            <component :is="link.icon" :size="18"/>
            <span>{{ link.name }}</span>
            <span class="gp-count" v-if="counts[link.id]!=null">{{ counts[link.id] }}</span>
          </a>
        </section>
      </nav>
      <span v-if="compactHint" aria-hidden="true" class="gp-hint" :style="{top:compactHint.top+'px'}">{{ compactHint.label }}</span>
      <div class="gp-profile">
        <span class="gp-avatar" :title="ctx.username+' · '+roles[ctx.role]">{{ [...ctx.username][0]?.toUpperCase() }}</span>
        <div><b :title="ctx.username">{{ ctx.username }}</b><small>{{ roles[ctx.role] }}</small></div>
        <button class="icon-btn" title="退出登录" aria-label="退出登录" @click="logout"><LogOut :size="16"/></button>
      </div>
    </aside>
    <div class="gp-workspace" :inert="menuOpen">
      <header class="gp-top">
        <button ref="openMenuButton" class="icon-btn gp-mobile" aria-label="打开导航" :aria-expanded="menuOpen" aria-controls="gp-sidebar" @click="menuOpen=true"><Menu :size="20"/></button>
        <button class="icon-btn gp-collapse" :title="compact?'展开侧栏':'收起侧栏'" :aria-label="compact?'展开侧栏':'收起侧栏'"
          aria-controls="gp-sidebar" :aria-expanded="!compact" @click="compact=!compact">
          <component :is="compact?PanelLeftOpen:PanelLeftClose" :size="18"/>
        </button>
        <div class="gp-crumb">
          <i class="gp-pulse" :class="{online}" :title="endpoint"/>
          <span :title="host">{{ host }}</span><ChevronRight :size="14"/>{{ title }}
        </div>
        <div class="gp-mobile gp-small-brand"><img width="24" height="24" alt="" src="/pine.svg"><span>GatePine</span></div>
        <span class="spacer"/>
        <a class="gp-revision" href="#releases" :title="'配置版本 v'+ctx.revision"><History :size="15"/>v{{ ctx.revision }}</a>
        <button class="icon-btn" title="导入或导出配置" aria-label="配置文件" @click="publishDialog?.show('file')"><CodeXml :size="17"/></button>
        <button v-if="ctx.dirty" class="icon-btn gp-discard" title="放弃草案" aria-label="放弃草案" @click="publishDialog?.show('discard')"><Undo2 :size="16"/></button>
        <button v-if="ctx.role!=='viewer'" class="btn gp-apply" :class="{primary:ctx.dirty||needsRecovery}" :disabled="!ctx.dirty&&!needsRecovery" @click="publishDialog?.show('preview')">
          <ArrowUpFromLine :size="15"/>预览发布
        </button>
        <span v-else class="badge">只读</span>
      </header>
      <main class="gp-main" aria-labelledby="gp-title">
        <div v-if="needsRecovery" role="alert" class="gp-editing failed"><CircleAlert :size="16"/>网关未就绪。请检查端口占用、证书与静态目录，修复后重新发布配置。</div>
        <div v-if="ctx.dirty" class="gp-editing" role="status"><Info :size="15"/>草案尚未发布，离开控制台前请发布或导出。</div>
        <div class="gp-heading">
          <h1 id="gp-title" ref="heading" tabindex="-1">{{ title }}</h1>
          <span v-if="ctx.page==='overview'" class="gp-health" :class="{online}"><Activity :size="14"/>{{ endpoint }}</span>
          <span class="spacer"/>
          <template v-if="monitor||ctx.page==='ai'">
            <small v-if="seen">更新于 {{ seen }}</small>
            <div class="gp-refresh">
              <button aria-label="刷新指标" title="立即刷新" :disabled="fetching" @click="refresh"><RefreshCw :size="14" :class="{'gp-spin':fetching}"/></button>
              <label>
                <select v-model="refreshSeconds" aria-label="自动刷新间隔" title="自动刷新间隔">
                  <option v-for="seconds in cadence" :key="seconds" :value="seconds">{{ seconds }} 秒</option>
                </select>
                <ChevronDown :size="13"/>
              </label>
            </div>
          </template>
        </div>
        <Overview v-if="monitor" :ctx="ctx" :metrics="metrics" :published="published" :pending="fetching" :error="metricError" @refresh="refresh"/>
        <template v-else-if="ctx.page==='ai'">
          <div v-if="metricError" class="gp-editing failed" role="alert"><CircleAlert :size="16"/>推理指标刷新失败，{{ metrics?'显示上次采样结果。':'请稍后重试。' }}</div>
          <AiGateway :ctx="ctx" :metrics="metrics" :published="published"/>
        </template>
        <Network v-else-if="['sites','routes','services','listeners'].includes(ctx.page)" :key="ctx.page" :ctx="ctx" :published="published"/>
        <Ops v-else :key="ctx.page" :ctx="ctx"/>
      </main>
      <footer class="gp-foot"><span class="mono">GatePine v{{ status?.version }}</span><span><Activity :size="14"/> {{ endpoint }}</span></footer>
    </div>
    <dialog class="gp-launcher" aria-label="快速导航" ref="launcher" @click.self="launcher?.close()">
      <div class="gp-command-bar">
        <Search :size="18"/>
        <input v-model="keyword" ref="searchBox" type="search" role="combobox" aria-expanded="true" aria-label="查找页面"
          aria-controls="gp-matches" :aria-activedescendant="shortcuts.length?'gp-jump-'+selected:undefined"
          placeholder="查找页面…" autocomplete="off" @keydown.esc.prevent="launcher?.close()" @keydown.down.prevent="move(1)"
          @keydown.up.prevent="move(-1)" @keydown.enter.prevent="!$event.isComposing && jumpTo(selected)"/>
        <button class="icon-btn" aria-label="关闭快速导航" @click="launcher?.close()"><X :size="17"/></button>
      </div>
      <div role="listbox" aria-label="可用页面" id="gp-matches">
        <button v-for="(link,i) in shortcuts" :key="link.id" :id="'gp-jump-'+i" role="option"
          :aria-selected="i===selected" tabindex="-1" @pointermove="selected=i" @click="jumpTo(i)">
          <component :is="link.icon" :size="16"/>{{ link.name }}
          <small>{{ link.group }}</small><CornerDownLeft :size="14"/>
        </button>
        <p v-if="shortcuts.length===0"><SearchX :size="20"/>未找到匹配的页面</p>
      </div>
      <footer aria-hidden="true"><kbd><ArrowUp :size="12"/></kbd><kbd><ArrowDown :size="12"/></kbd>选择
        <kbd><CornerDownLeft :size="12"/></kbd>前往<span class="spacer"/><kbd>esc</kbd>关闭
      </footer>
    </dialog>
    <Publish ref="publishDialog" :ctx="ctx" :published="published" @published="applied" @merge="openMerge"/>
    <DraftConflict v-if="merge" :ctx="ctx" :draft="merge.draft" :kind="merge.kind"
      :initial="{revision:ctx.revision,config:published,ready:readyAtLoad}" @finish="finishMerge"/>
    <Transition>
      <div v-if="message" role="status" class="gp-toast" :class="message.type">
        <CircleCheck v-if="message.type==='success'" :size="18"/><CircleAlert v-else-if="message.type==='error'" :size="18"/><Info v-else :size="18"/>
        {{ message.text }} <button class="icon-btn" aria-label="关闭提示" @click="message=undefined"><X :size="15"/></button>
      </div>
    </Transition>
  </div>
</template>
