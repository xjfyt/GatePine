<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue'
import { ArrowLeft, Copy, ScanEye } from 'lucide-vue-next'
import type { Context } from '../../types'
import { ApiError } from '../../client'
import Dialog from '../ops/Dialog.vue'
import { lifetimes, localTime, project, remaining, sitePath, siteToken, type Site } from './site'
import { scope, verifyGrant, type Catalog, type Grant, type GrantList } from './grants'
import SiteSummary from './SiteSummary.vue'

const {ctx,catalog} = defineProps<{ctx:Context;catalog:Catalog}>()
const emit = defineEmits<{close:[];revoke:[grant:Grant]}>()
const query = ref('')
const selected = ref('')
const ttl = ref(15)
const preview = shallowRef<Site>()
const grant = shallowRef<Grant>()
const busy = ref(false)
const error = ref('')
const copied = ref('')
const address = location.origin+sitePath
const link = ref<HTMLInputElement>()
const output = ref<HTMLTextAreaElement>()
const title = computed(()=>grant.value ? '临时授权已签发' : preview.value ? '核对接收人视图' : '新建临时授权')
const visible = computed(()=>{
  const term=query.value.trim().toLowerCase()
  return catalog.choices.filter(c=>!term || [c.host,c.listenerId,c.protocol,String(c.port)]
    .some(text=>text.toLowerCase().includes(term)))
})
const current = computed(()=>visible.value.find(c=>c.listenerId+'/'+c.host===selected.value))
let ticket=0
let expiration=0
let expires=0
function reset() {
  ++ticket
  error.value=copied.value=''
  busy.value=false
  preview.value=grant.value=undefined
  clearTimeout(expiration)
  expires=0
  if (output.value) output.value.value=''
}
watch(query,()=>{selected.value='';reset()},{flush:'sync'})
watch([selected,ttl],reset,{flush:'sync'})
function hide() {
  if (document.hidden) reset()
}
onMounted(()=>{
  // Wipe the output synchronously, before the parent unmounts the dialog.
  window.addEventListener('pagehide',reset)
  document.addEventListener('visibilitychange',hide)
})
onBeforeUnmount(()=>{
  reset()
  window.removeEventListener('pagehide',reset)
  document.removeEventListener('visibilitychange',hide)
})

function close() {
  reset()
  emit('close')
}
function revoke(item:Grant) {
  reset()
  emit('revoke',item)
}
async function copy(kind:'地址'|'凭证') {
  const target = kind==='地址' ? link.value : output.value
  if (!target || !grant.value) return
  if (document.hidden || performance.now()>=expires) return close()
  const id = ticket
  try {
    await navigator.clipboard.writeText(target.value)
    if (id===ticket) copied.value=kind+'已复制'
  } catch {
    if (id!==ticket) return
    target.focus()
    target.select()
    copied.value='请手动复制已选中的'+kind
  }
}
async function submit() {
  if (busy.value || grant.value || document.hidden) return
  const choice=current.value
  if (!choice || !lifetimes.includes(ttl.value)) {
    error.value='请选择有效的站点范围与查看时长。'
    return
  }
  const issuing = !!preview.value
  const fields = scope(choice,catalog.revision)
  const id=++ticket
  const started=performance.now()
  busy.value=true
  error.value=''
  try {
    if (!issuing) {
      const result = await ctx.api<Site>('/site-grants/preview','POST',fields)
      if (ticket===id && !document.hidden) preview.value=project(result,choice)
      return
    }
    const receipt = await ctx.api<{site:Site;grant:Grant;token:string}>('/site-grants','POST',{...fields,ttlMinutes:ttl.value})
    if (ticket!==id || document.hidden) return
    const site=project(receipt.site,choice)
    if (!siteToken.test(receipt.token)) throw new Error()
    const latest=await ctx.api<GrantList>('/site-grants')
    if (ticket!==id || document.hidden) return
    const item=verifyGrant(latest,receipt.grant,choice,catalog.revision,ctx.username)
    expires=started+remaining(item.expiresAt,site.checkedAt)
    const validFor=expires-performance.now()
    if (validFor<=0) throw new Error()
    grant.value=item
    preview.value=undefined
    expiration=window.setTimeout(close,validFor)
    // The credential only lives in this response and the one-time output.
    // Never put it in the API key model, a toast, a URL or a draft.
    await nextTick()
    if (ticket===id && !document.hidden && output.value) output.value.value=receipt.token
  } catch (err) {
    if (ticket!==id) return
    if (err instanceof ApiError && err.status===409) {
      close()
      ctx.toast('已发布版本或授权数量已变化，请重新选择。','error')
    } else if (issuing) {
      close()
      ctx.toast('无法确认签发结果，请核对列表，撤销多余授权后再试。','error')
    } else error.value='无法预览此范围，请核对域名、入口和当前配置。'
  } finally { if (ticket===id) busy.value=false }
}
</script>

<template>
  <Dialog :key="title" :title="title" :icon="ScanEye" :busy="busy" :error="error"
    :submit="grant ? undefined : preview ? '签发临时凭证' : '预览可见内容'" @submit="submit" @close="close">
    <template v-if="grant">
      <div><strong>{{ grant.host }}</strong>
        <p class="ops-tip">{{ grant.listenerId }} · {{ localTime(grant.expiresAt) }} 到期</p>
      </div>
      <label>查看地址
        <input ref="link" aria-label="查看地址" readonly spellcheck="false" :value="address" @focus="link?.select()">
      </label>
      <label>临时站点凭证
        <textarea ref="output" rows="3" aria-label="临时站点凭证" readonly autocomplete="off" spellcheck="false"
          class="op-mono" @focus="output?.select()"/>
      </label>
      <div class="copy">
        <button class="op-btn" type="button" @click="copy('地址')"><Copy :size="14"/>复制地址</button>
        <button class="op-btn primary" type="button" @click="copy('凭证')"><Copy :size="14"/>复制凭证</button>
      </div>
      <p v-if="copied" role="status" class="copied">{{ copied }}</p>
      <p class="ops-tip">先复制凭证。关闭面板或切换标签页后，凭证会清空。可随时回到授权列表复制查看地址，分开发送。</p>
      <button type="button" class="op-btn danger cancel" @click="grant && revoke(grant)">撤销此授权</button>
    </template>
    <template v-else-if="preview">
      <div class="review">
        <button type="button" class="op-btn compact" :disabled="busy" @click="reset"><ArrowLeft :size="14"/>返回修改</button>
        <span>v{{ catalog.revision }} · {{ current?.listenerId }} · {{ ttl }} 分钟</span>
      </div>
      <SiteSummary :site="preview"/>
      <p class="ops-tip">接收人只能看到以上摘要。配置换版或你退出登录时，查看权限随即失效。</p>
    </template>
    <template v-else>
      <p>已发布 v{{ catalog.revision }} · 仅限一个入口和一个精确域名</p>
      <label v-if="catalog.choices.length>10">查找域名或入口
        <input v-model="query" type="search" placeholder="域名、监听器、协议或端口" maxlength="253">
      </label>
      <label>站点范围
        <select v-model="selected" aria-label="站点范围" required>
          <option value="" disabled>{{ visible.length ? '选择域名与入口' : '没有匹配的站点' }}</option>
          <option v-for="item in visible.slice(0,100)" :key="item.listenerId+'/'+item.host" :value="item.listenerId+'/'+item.host">
            {{ item.host }} · {{ item.protocol.toUpperCase() }} {{ item.port }} · {{ item.listenerId }}
          </option>
        </select>
        <small v-if="visible.length>100" class="ops-tip">显示前 100 个范围，请缩小搜索条件。</small>
      </label>
      <p class="ops-tip">通配、默认主机、IP 地址和含 AI 路由的范围已排除。</p>
      <fieldset>
        <legend>查看时长</legend>
        <div class="durations">
          <button v-for="duration in lifetimes" type="button" :key="duration" :aria-pressed="ttl===duration"
            @click="ttl=duration">{{ duration }} 分钟</button>
        </div>
        <p class="ops-tip">最长不超过本次登录的剩余时间。</p>
      </fieldset>
    </template>
  </Dialog>
</template>

<style scoped>
fieldset{border:0;padding:0;margin:0;min-inline-size:0}
legend{font-size:13px;font-weight:560;padding:0}
select{max-width:100%;text-overflow:ellipsis}
.durations{display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:7px;margin:8px 0}
.durations button{border:1px solid var(--line);font-size:13px;min-height:37px;border-radius:8px;font-weight:550}
.durations button[aria-pressed=true]{border-color:#6499ec;background:var(--soft);color:var(--blue)}
.review,.copy{display:flex;align-items:center;gap:8px;flex-wrap:wrap;justify-content:space-between}
.copy button{flex:1}
.copied{color:#087466;font-size:13px}
.review span{color:#435878;font-size:13px;overflow-wrap:anywhere}
.cancel{justify-self:start}
textarea{overflow-wrap:anywhere;resize:none}
@media(max-width:400px){.durations{grid-template-columns:repeat(2,minmax(0,1fr))}.copy button{padding-inline:5px}}
</style>
