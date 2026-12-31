<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue'
import { Globe2, LayoutList, Link2, Plus, RefreshCw, ScanEye, TriangleAlert } from 'lucide-vue-next'
import type { Context } from '../../types'
import { ApiError } from '../../client'
import Dialog from '../ops/Dialog.vue'
import Pager from '../ops/Pager.vue'
import { usePage } from '../ops/shared'
import { localTime, siteChoices, sitePath } from './site'
import { catalog, grantLimit, type Catalog, type Grant } from './grants'
import IssueGrant from './IssueGrant.vue'

const { ctx } = defineProps<{ ctx:Context }>()
const {page,visible} = usePage()
const data = shallowRef<Catalog>()
const updated = ref('')
const creating = ref(false)
const revoking = ref<Grant>()
const loading = ref(false)
const deleting = ref(false)
const failure = ref('')
let ticket = 0
let poll = 0
const address = location.origin+sitePath
const manualAddress = ref(false)

async function copyAddress() {
  try {
    await navigator.clipboard.writeText(address)
    manualAddress.value=false
    ctx.toast('已复制查看地址，地址中没有凭证。','success')
  } catch {
    manualAddress.value=true
  }
}

async function refresh() {
  if (ctx.role!=='admin' || document.hidden || creating.value || revoking.value) return
  const current = ++ticket
  loading.value = true
  failure.value = ''
  try {
    const next = await catalog(ctx.api,siteChoices,data.value)
    if (current!==ticket) return
    if (data.value?.revision!==next.revision) page.value=1
    data.value = next
    updated.value = localTime(new Date().toISOString())
  } catch (err) {
    if (current!==ticket) return
    data.value=undefined
    failure.value = err instanceof ApiError && err.status===403 ? '此功能需要管理员登录会话。'
      : '无法核对有效授权，请确认已发布配置可用后重试。'
  } finally { if (current===ticket) loading.value=false }
}
function close() {
  creating.value=false
  revoking.value=undefined
  void refresh()
}
function confirm(item:Grant) {
  creating.value=false
  revoking.value=item
}
async function revoke() {
  if (deleting.value || !revoking.value) return
  const current=++ticket
  deleting.value=true
  try {
    await ctx.api('/site-grants/'+encodeURIComponent(revoking.value.id),'DELETE')
    if (ticket===current) ctx.toast('已撤销站点查看权限。','success')
  } catch (err) {
    if (ticket===current) {
      if (err instanceof ApiError && err.status===404) ctx.toast('该授权已失效。')
      else ctx.toast('无法确认撤销结果，请核对授权列表。','error')
    }
  } finally {
    if (ticket===current) {
      deleting.value=false
      close()
    }
  }
}
function reset() {
  ++ticket
  creating.value=deleting.value=loading.value=false
  revoking.value=data.value=undefined
  failure.value=updated.value=''
}
function enter() {
  reset()
  void refresh()
}
function restored(event:PageTransitionEvent) {
  if (event.persisted) enter()
}
watch(()=>[ctx.username,ctx.role,ctx.draftOwnerId,ctx.revision],enter,{flush:'sync',immediate:true})
onMounted(()=>{
  document.addEventListener('visibilitychange',enter)
  window.addEventListener('pagehide',reset)
  window.addEventListener('pageshow',restored)
  poll=window.setInterval(()=>{if (!loading.value) void refresh()},30000)
})
onBeforeUnmount(()=>{
  reset()
  clearInterval(poll)
  document.removeEventListener('visibilitychange',enter)
  window.removeEventListener('pagehide',reset)
  window.removeEventListener('pageshow',restored)
})
</script>

<template>
  <div class="ops-stack">
    <section class="ops-card introduction">
      <div class="mark"><ScanEye :size="23"/></div>
      <div>
        <h2>临时站点查看 <span v-if="data">已发布 v{{ data.revision }}</span></h2>
        <p>只读分享指定入口与域名的路由数量和证书有效期。最长 60 分钟。</p>
        <button type="button" class="share-address" @click="copyAddress">
          <Link2 :size="14"/>复制查看地址
        </button>
        <label v-if="manualAddress" class="manual-address">
          请手动复制查看地址
          <input :value="address" readonly @focus="($event.target as HTMLInputElement).select()">
        </label>
        <p v-if="ctx.dirty" class="draft">本次不包含未发布草案。</p>
      </div>
      <button class="op-btn primary" @click="creating=true"
        :disabled="loading || !data?.choices.length || data.grants.length>=grantLimit">
        <Plus :size="16"/>新建临时授权
      </button>
    </section>
    <section class="ops-card" aria-label="临时授权列表">
      <header>
        <h3>有效授权 <span v-if="data">{{ data.grants.length }} / {{ grantLimit }}</span></h3>
        <small v-if="updated && data">更新于 {{ updated }}</small>
        <button class="op-icon" :disabled="loading" aria-label="刷新临时授权" @click="refresh">
          <RefreshCw :size="15" :class="{'op-spin':loading}"/>
        </button>
      </header>
      <div v-if="failure" class="ops-empty" role="alert">
        <TriangleAlert/><strong>{{ failure }}</strong><button class="op-btn" @click="refresh">重新读取</button>
      </div>
      <div v-else-if="!data" class="ops-empty" role="status">正在读取已发布范围…</div>
      <div v-else-if="!data.grants.length" class="ops-empty">
        <template v-if="data.choices.length">
          <LayoutList/><strong>暂无有效授权</strong>
          <p>可从 {{ data.choices.length }} 个站点范围中选择一个，预览接收人能看到的内容。</p>
        </template>
        <template v-else>
          <Globe2/><strong>暂无可授权的站点</strong>
          <p>请先发布使用精确域名的 HTTP 或 HTTPS 路由。含 AI 路由的域名暂不支持。</p>
        </template>
      </div>
      <template v-else>
        <p v-if="data.grants.length>=grantLimit" class="ops-failure">已达有效授权上限，请先撤销不再使用的授权。</p>
        <div v-for="item in visible(data.grants)" :key="item.id" class="grant">
          <div><strong>{{ item.host }}</strong><small>{{ item.listenerId }} · {{ item.id.slice(0,8) }}</small></div>
          <div><small>签发人 · {{ item.createdBy }}</small>{{ localTime(item.createdAt) }}</div>
          <div><small>到期时间</small>{{ localTime(item.expiresAt) }}</div>
          <button class="op-btn danger compact" :disabled="loading" @click="confirm(item)">撤销</button>
        </div>
        <Pager v-model="page" :count="data.grants.length"/>
      </template>
    </section>
    <p class="ops-tip">重新发布、回滚、网关重启或签发人的登录会话失效时，授权随即失效。</p>
    <IssueGrant v-if="data && creating" :ctx="ctx" :catalog="data" @close="close" @revoke="confirm"/>
    <Dialog v-if="revoking" title="撤销临时授权" danger submit="确认撤销" :busy="deleting" @close="close" @submit="revoke">
      <p>撤销后，持有人将无法再次读取 <strong>{{ revoking.host }}</strong> 的摘要。</p>
      <div class="ops-tip">{{ revoking.listenerId }} · {{ revoking.createdBy }} · {{ localTime(revoking.createdAt) }}</div>
      <code class="op-mono">{{ revoking.id }}</code>
    </Dialog>
  </div>
</template>

<style scoped>
.introduction,.grant,header {display:grid;align-items:center;gap:14px;padding:18px 20px;overflow-wrap:anywhere}
.introduction {grid-template-columns:auto minmax(0,1fr) auto}
.mark {display:grid;place-items:center;border-radius:14px;color:var(--blue);background:linear-gradient(135deg,#e5edff,#f7fbff);
  width:48px;aspect-ratio:1;border:1px solid #dae7fe}
h2,h3 {display:flex;align-items:center;flex-wrap:wrap;gap:8px}
h2 span,h3 span {font-size:12px;border-radius:6px;background:var(--soft);color:var(--blue);font-weight:550;padding:2px 8px}
.introduction p {font-size:13px;margin-top:4px;color:var(--muted)}
.share-address {display:inline-flex;align-items:center;gap:5px;padding:5px 0;font-weight:550;font-size:13px;color:var(--blue)}
.share-address:hover {text-decoration:underline}
.manual-address {display:grid;gap:4px;min-width:0;color:var(--muted);font-size:12px}
.manual-address input {width:100%;min-width:0}
.introduction .draft {color:#8f560d}
header {grid-template-columns:1fr auto auto;padding-block:11px;gap:8px}
small {display:block;font-size:12px;color:var(--muted)}
.grant {grid-template-columns:1.5fr 1fr 1fr auto;font-size:13px;border-top:1px solid var(--subline)}
.grant strong {font-size:14px}
.grant:hover {background:var(--hover)}
@container ops (max-width:720px){
  .introduction,header,.grant {gap:10px;padding:14px}
  .introduction {grid-template-columns:auto minmax(0,1fr)}
  .introduction button {grid-column:1/-1}
  .mark {width:36px}
  .grant {grid-template-columns:repeat(2,minmax(0,1fr))}
  .grant div:first-child {grid-column:1/-1;padding-right:62px;grid-row:1}
  .grant button {grid-column:2;grid-row:1;justify-self:end}
}
@container ops (max-width:440px){
  header {grid-template-columns:1fr auto}
  header small {grid-row:2;grid-column:1/-1}
  .grant {grid-template-columns:minmax(0,1fr)}
  .grant button {grid-column:1}
}
</style>
