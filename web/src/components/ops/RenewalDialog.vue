<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from 'vue'
import { ArrowLeft, ArrowUpRight, CalendarClock, ChevronDown, FileCheck2, Globe2, Server, ShieldCheck } from 'lucide-vue-next'
import type { Context, Revision } from '../../types'
import { covers, renewalCommand, type RenewalPlan } from './RenewalCommand'
import Dialog from './Dialog.vue'
import { message } from './shared'

const { ctx } = defineProps<{ctx: Context}>()
const emit = defineEmits<{close:[]}>()
const active = ref<Revision>()
const materials = ref<{id:string;names:string[]}[]>([])
const loading = ref(false)
const failure = ref('')
const preview = ref(false)
const code = ref<HTMLTextAreaElement>()
const methods = [
  {type:'pem',label:'PEM 同步',icon:FileCheck2},
  {type:'webroot',label:'HTTP 验证',icon:Globe2},
  {type:'dns',label:'DNS 验证',icon:Server},
] as const

// Always fetch live bindings. Draft listeners and pending replacements must
// never be mistaken for deployed targets by the external renewal process.
async function load() {
  loading.value = true
  failure.value = ''
  try {
    const current = await ctx.api<Revision>('/config')
    const info = await ctx.api<{id:string;names:string[];revision:number}[]>('/certificates')
    if (info.some(c => c.revision!==current.revision) || current.revision !== (await ctx.api<Revision>('/config')).revision)
      throw new Error('读取期间版本已变更，请重新加载。')
    active.value = current
    materials.value = info
    cert.value = available.value[0]?.id ?? ''
  } catch(err) {
    failure.value = message(err)
  } finally { loading.value = false }
}
onMounted(load)
const cert = ref('')
const listener = ref('')
const source = ref<RenewalPlan['source']>('pem')
const sni = ref('')
const port = ref(443)
const connect = ref('')
const days = ref(30)
const hours = ref(12)
const adminPort = ref(9080)
const directory = ref('')
const webroot = ref('/srv/acme')
const plugin = ref('dns-cloudflare')
const dnsFile = ref('/run/secrets/dns.ini')
const agree = ref(false)
const email = ref('')
const tokenFile = ref('/run/secrets/gatepine-token')
const statusDir = ref('')
const caFile = ref('')
const acmeDirectory = ref('')
const acmeCaFile = ref('')
const acmeConfigDir = ref('')
const acmePanel = ref<HTMLDetailsElement>()
const acmeOpen = ref(false)
const customAcme = computed(()=>!!(acmeDirectory.value || acmeCaFile.value || acmeConfigDir.value))
const available = computed(()=>{
  const bound=new Set(active.value?.config.listeners.filter(l=>l.protocol==='https').flatMap(l=>l.certificateIds))
  return materials.value.filter(c=>bound.has(c.id) && c.names?.length)
})
const names = computed(()=>available.value.find(c=>c.id===cert.value)?.names ?? [])
const bindings = computed(()=>active.value?.config.listeners.filter(l=>l.protocol==='https' && l.certificateIds.includes(cert.value)) ?? [])
const selected = computed(()=>bindings.value.find(l=>l.id===listener.value))
const hosts = computed(()=>{
  const routes = active.value?.config.routes.filter(r=>r.listenerId===listener.value).map(r=>r.host) ?? []
  return Array.from(new Set([...routes,...names.value].filter(n=>covers(names.value,n))))
})
watch(cert,id=>{
  listener.value = bindings.value[0]?.id ?? ''
  directory.value = '/etc/letsencrypt/live/'+id
  agree.value = false
})
watch([selected,cert],()=>{
  const l=selected.value
  connect.value=l?.bind==='::'?'::1':(!l || l.bind==='0.0.0.0')?'127.0.0.1':l.bind
  port.value=l?.port ?? 443
  sni.value=hosts.value[0] ?? ''
})
watch([source,acmeDirectory],()=>agree.value=false)
const plan = computed(()=>renewalCommand({
  id:cert.value, listener:listener.value, names:names.value,
  source:source.value, sni:sni.value, connect:connect.value, port:port.value,
  days:days.value, hours:hours.value, adminPort:adminPort.value,
  directory:source.value==='webroot'?webroot.value:directory.value, tokenFile:tokenFile.value,
  statusDir:statusDir.value,
  acmeDirectory:acmeDirectory.value, acmeCaFile:acmeCaFile.value, acmeConfigDir:acmeConfigDir.value,
  caFile:caFile.value, agree:agree.value, email:email.value, dnsPlugin:plugin.value, dnsFile:dnsFile.value,
}))
const invalidAcme = computed(()=>failure.value ? plan.value.field : undefined)
function go(page:string) {
  emit('close')
  ctx.navigate(page)
}
async function submit() {
  failure.value=''
  if (plan.value.error) {
    failure.value=plan.value.error
    const field=plan.value.field
    if (field) {
      if (acmePanel.value) acmePanel.value.open=true
      await nextTick()
      acmePanel.value?.querySelector<HTMLInputElement>('input[name="'+field+'"]')?.focus()
    }
    return
  }
  if (!preview.value) { preview.value=true; return }
  try {
    await navigator.clipboard.writeText(plan.value.command)
    ctx.toast('已复制续期命令，请在网关宿主机运行。','success')
  } catch {
    code.value?.select()
    failure.value='浏览器无法写入剪贴板，请手动复制已选中的命令。'
  }
}
watch(plan,()=>{if(!loading.value && active.value) failure.value=''})
</script>
<template>
  <Dialog :key="String(preview)" title="证书自动续期" :icon="CalendarClock" wide
    :subtitle="preview ? '在网关宿主机的 GatePine 项目目录执行，复制不会启动进程。' : '为已发布的 HTTPS 入口生成外部续期命令。'"
    :submit="!available.length ? '' : preview ? '复制命令' : '生成命令'" :error="failure" @submit="submit" @close="emit('close')">
    <p v-if="loading" class="ops-tip" role="status">正在核对已发布的证书与监听器…</p>
    <template v-else-if="!active">
      <button type="button" class="op-btn" @click="load">重新加载</button>
    </template>
    <div v-else-if="!available.length" class="ops-empty">
      <CalendarClock/><strong>暂无可续期的证书</strong>
      <span>导入证书、绑定 HTTPS 监听器并发布后，即可配置外部续期。</span>
      <button type="button" class="op-btn" @click="go('listeners')">前往网络监听<ArrowUpRight :size="14"/></button>
    </div>
    <template v-else-if="preview">
      <div class="hint"><CalendarClock :size="17"/><span>每 {{ hours }} 小时检查一次，到期前 {{ days }} 天进入轮换窗口。生效后将核验 {{ sni }} 的 TLS 握手。</span></div>
      <label>宿主机命令 · POSIX Shell
        <textarea ref="code" class="command" aria-label="续期命令" rows="10" readonly spellcheck="false"
          :value="plan.command" @focus="code?.select()"/>
      </label>
      <p class="ops-tip">需要 Python 3.9 及以上版本。请先核对路径、授权与端口，再由进程管理器持续运行。避免重复调度同一证书。监控外部进程日志，并在访问密钥到期前及时更换文件。</p>
      <p v-if="source!=='pem' && acmeDirectory" class="ops-tip">已选择自定义 ACME 服务。执行前请核对签发地址、信任的 CA 和独立的 Certbot 配置目录。此处仅生成命令，未访问签发服务。</p>
      <p v-if="statusDir" class="ops-tip">运行前请确认报告目录已存在，网关已通过 GATEPINE_RENEWAL_DIR 读取同一目录。任务启动后回到域名证书页面，刷新查看续期记录。</p>
      <button type="button" class="op-btn edit" @click="preview=false;failure=''"><ArrowLeft :size="14"/>返回修改</button>
    </template>
    <template v-else>
      <div class="ops-grid">
        <label>证书 · 已发布 v{{ active.revision }}
          <select v-model="cert" aria-label="续期证书"><option v-for="c in available" :key="c.id" :value="c.id">{{ c.id }}</option></select>
        </label>
        <label>HTTPS 监听器
          <select v-model="listener" aria-label="核验监听器"><option v-for="l in bindings" :key="l.id" :value="l.id">{{ l.id }} · {{ l.port }}</option></select>
        </label>
      </div>
      <p class="ops-tip names">{{ names.join('、') }}<br v-if="bindings.length>1"/><span v-if="bindings.length>1">同一证书影响 {{ bindings.length }} 个监听器，请另行核验其余入口。</span></p>
      <div class="ops-grid">
        <label>握手域名 · SNI<input v-model.trim="sni" list="renewal-domains" required spellcheck="false" placeholder="输入具体域名"/></label>
        <datalist id="renewal-domains"><option v-for="host in hosts" :key="host" :value="host"/></datalist>
        <div class="pair">
          <label>直连 IP<input v-model.trim="connect" required spellcheck="false"/></label>
          <label>宿主端口<input v-model.number="port" type="number" required min="1" max="65535"/></label>
        </div>
      </div>
      <div class="ops-grid">
        <label>到期前启动（天）<input v-model.number="days" type="number" min="1" max="90" required/></label>
        <label>检查间隔（小时）<input v-model.number="hours" type="number" min="1" max="24" required/></label>
      </div>
      <div class="methods" role="group" aria-label="证书来源">
        <button v-for="m in methods" :key="m.type" type="button" :aria-pressed="source===m.type" @click="source=m.type">
          <component :is="m.icon" :size="15"/>{{ m.label }}
        </button>
      </div>
      <label v-if="source==='pem'">证书目录<input v-model.trim="directory" required/>
        <span class="ops-tip">由现有签发程序更新 fullchain.pem 和 privkey.pem。续期工具负责同步和验证。</span>
      </label>
      <template v-else>
        <label v-if="source==='webroot'">Certbot 验证根目录<input v-model.trim="webroot" required/>
          <span class="ops-tip">需安装 Certbot。签发方须能访问所有域名的 HTTP-01 挑战路径，公有 CA 需开放公网 80 端口。</span>
        </label>
        <div v-else class="ops-grid">
          <label>已安装的 Certbot 插件<input v-model.trim="plugin" required/></label>
          <label>DNS 凭据文件路径<input v-model.trim="dnsFile" required/></label>
        </div>
        <label>Certbot 通知邮箱<input v-model.trim="email" type="email" required placeholder="admin@example.com"/></label>
        <details ref="acmePanel" class="acme" :open="acmeOpen" @toggle="acmeOpen=!!acmePanel?.open">
          <summary>
            <Server :size="15" aria-hidden="true"/>自定义 ACME 服务
            <span :class="{configured:customAcme}">{{ invalidAcme ? '请核对' : customAcme ? '已填写' : '可选' }}</span>
            <ChevronDown :size="15" aria-hidden="true"/>
          </summary>
          <div class="acme-fields">
            <label>ACME 目录 URL
              <input v-model="acmeDirectory" name="acmeDirectory" inputmode="url" spellcheck="false" autocapitalize="off"
                aria-label="ACME 目录 URL" aria-describedby="acme-directory-help" :aria-invalid="invalidAcme==='acmeDirectory'"
                placeholder="https://acme.example.org:8443/directory"/>
              <span id="acme-directory-help" class="ops-tip">仅填可信的 HTTPS 目录地址，不含凭据。三项均留空时沿用 Certbot 默认设置。</span>
            </label>
            <div class="ops-grid">
              <label>ACME CA 文件路径
                <input v-model="acmeCaFile" name="acmeCaFile" spellcheck="false" autocapitalize="off"
                  aria-label="ACME CA 文件路径" aria-describedby="acme-ca-help" :aria-invalid="invalidAcme==='acmeCaFile'"
                  placeholder="/etc/gatepine/acme-root.pem"/>
                <span id="acme-ca-help" class="ops-tip">可选，仅供 Certbot 验证签发服务。网关握手使用下方的入口 CA。</span>
              </label>
              <label>Certbot 配置目录
                <input v-model="acmeConfigDir" name="acmeConfigDir" spellcheck="false" autocapitalize="off"
                  aria-label="Certbot 配置目录" aria-describedby="acme-config-help" :aria-required="!!acmeDirectory"
                  :aria-invalid="invalidAcme==='acmeConfigDir'" placeholder="/var/lib/gatepine-renew/internal/config"/>
                <span id="acme-config-help" class="ops-tip">自定义签发时必填。每个 CA 使用独立目录，请避开默认的 /etc/letsencrypt。</span>
              </label>
            </div>
          </div>
        </details>
        <label class="op-check"><input v-model="agree" type="checkbox" required/>我有权为以上全部域名签发证书，已阅读并接受 CA 服务条款。</label>
      </template>
      <details>
        <summary>本机管理端口和私有 CA</summary>
        <div class="ops-grid">
          <label>管理端口 · 127.0.0.1<input v-model.number="adminPort" type="number" min="1" max="65535" required/></label>
          <label>入口 CA 文件路径<input v-model.trim="caFile" placeholder="可选"/></label>
        </div>
      </details>
      <label>访问密钥文件路径<input v-model.trim="tokenFile" required spellcheck="false"/></label>
      <label>续期状态目录<input v-model.trim="statusDir" spellcheck="false" maxlength="512" placeholder="可选，例如 /var/lib/gatepine-renew/status"/>
        <span class="ops-tip">单独创建一个目录供续期用户写入。网关通过 GATEPINE_RENEWAL_DIR 只读访问同一目录，显示检查、发布和握手记录。留空不写报告。</span>
      </label>
      <div class="hint"><ShieldCheck :size="17"/><span>仅填文件路径。请为续期任务创建独立的管理员
        <button type="button" @click="go('keys')">访问密钥<ArrowUpRight :size="12"/></button>，授权读取配置、发布与回滚、导入证书。密钥文件仅限属主读取。</span>
      </div>
    </template>
  </Dialog>
</template>
<style scoped>
.names { min-height:20px; max-height:72px; overflow:auto; margin-top:-6px }
.pair { display:grid; grid-template-columns:minmax(0,1fr) 96px; gap:12px }
.methods { display:grid; grid-template-columns:repeat(3,minmax(0,1fr)); background:var(--bg); border-radius:9px; padding:4px; gap:4px }
.methods button { color:var(--muted); display:flex; justify-content:center; align-items:center; font-size:13px; gap:6px; border-radius:7px; padding:8px 3px }
.methods button[aria-pressed=true] { color:var(--blue); background:var(--panel); box-shadow:0 1px 4px #14347720; font-weight:600 }
.hint { color:var(--navy); background:var(--soft); border-radius:9px; padding:12px; font-size:12px; display:flex; align-items:flex-start; gap:8px; line-height:1.7 }
.hint svg { flex:none; margin-top:2px }
.hint button { color:var(--blue); font-weight:600 }
summary { cursor:pointer; font-size:13px; color:var(--blue) }
details>div { margin-top:12px }
.acme { min-width:0; border:1px solid var(--subline); border-radius:10px; padding:12px 14px }
.acme summary { display:flex; align-items:center; gap:7px; list-style:none; font-weight:550 }
.acme summary::-webkit-details-marker { display:none }
.acme summary:focus-visible { outline:2px solid var(--blue); outline-offset:4px; border-radius:4px }
.acme summary span { margin-left:auto; font-size:12px; font-weight:450; color:var(--muted) }
.acme summary .configured { color:var(--blue) }
.acme[open] summary svg:last-child { transform:rotate(180deg) }
.acme-fields { display:grid; grid-template-columns:minmax(0,1fr); gap:12px }
.acme-fields label { align-content:start; min-width:0 }
.acme-fields input[aria-invalid=true] { border-color:var(--danger) }
.command { width:100%; resize:vertical; padding:14px; border:1px solid #d4e1ff; background:#f5f8ff; color:var(--navy); font:12px/1.6 ui-monospace,monospace; white-space:pre-wrap; overflow-wrap:anywhere }
.edit { justify-self:start }
@media(max-width:560px){
  .methods button { font-size:12px }
  .acme { padding:12px }
  .acme-fields input { font-size:16px; min-height:42px }
  .methods svg { display:none }
}
</style>
