<script setup lang="ts">
import { computed, ref } from 'vue'
import { ArrowRightLeft, CircleCheck, Files, Globe2, Layers3, Network, Route as RouteIcon, Server } from 'lucide-vue-next'
import type { Config, Listener, Route, Service } from '../../types'
import { address, checkListener, checkNote, checkService, validSite } from './resources'
import { checkPrefix, exampleRewrite } from './pairs'

const props = defineProps<{ config: Config }>()
const emit = defineEmits<{ save: [value: Config], cancel: [] }>()

const kinds = [
  { id: 'proxy', icon: ArrowRightLeft, title: '反向代理', detail: '转发给后端' },
  { id: 'static', icon: Files, title: '静态网站', detail: '托管本地文件' },
  { id: 'mixed', icon: Layers3, title: '混合站点', detail: '静态前端 + API' },
]
const kind = ref('proxy')
const files = computed(() => kind.value !== 'proxy')
const proxy = computed(() => kind.value !== 'static')
const listeners = computed(() => props.config.listeners.filter(l => ['http', 'https'].includes(l.protocol)))
const services = computed(() => props.config.services.filter(s => ['http', 'https', 'h2c'].includes(s.protocol)))
const domain = ref('')
const host = computed(() => domain.value.trim().toLowerCase().replace(/\.$/, ''))
const listenerId = ref(listeners.value[0]?.id ?? '')
const certificateId = ref(props.config.certificates[0]?.id ?? '')
const serviceId = ref('')
const origin = ref('')
const note = ref('')
const llm = ref(false)
const replacement = ref('')
const selectedService = computed(() => services.value.find(s => s.id === serviceId.value))
const mount = ref('')
const spa = ref(true)
const prefix = ref('/api')
const strip = ref(true)
const protocol = ref('http')
const bind = ref('127.0.0.1')
const port = ref(8080)
const submitted = ref(false)

function changeProtocol() {
  if (port.value === 8080 || port.value === 8443) port.value = protocol.value === 'https' ? 8443 : 8080
}

function unused(base: string, entries: {id: string}[]) {
  const ids = new Set(entries.map(item => item.id))
  let candidate = base
  let i = 1
  while (ids.has(candidate)) candidate = base + '-' + (++i)
  return candidate
}

function newService(id: string): Service {
  const raw = origin.value.trim()
  if (/:\/?$/.test(raw) || !/^https?:\/\/[^\s@/?#\\]+\/?$/i.test(raw)) {
    throw new Error('上游地址只需协议、主机和可选端口，如 http://orders:8080。')
  }
  let url: URL
  try { url = new URL(raw) } catch { throw new Error('无法解析上游地址，请检查主机与端口。') }
  const upstream = url.hostname.replace(/^\[|\]$/g, '')
  const secure = url.protocol === 'https:'
  const targetPort = url.port ? Number(url.port) : (secure ? 443 : 80)
  return {
    id, note: note.value.trim(), llm: llm.value, protocol: secure ? 'https' : 'http',
    endpoints: [{ host: upstream, port: targetPort, backup: false, weight: 1 }],
    preserveHost: false, timeoutMs: 30000, retries: 0,
    healthPath: '', serverName: secure ? upstream : '',
  }
}

function assemble(): Config {
  const cfg = props.config
  const name = host.value
  const issue = checkNote(note.value)
  if (issue) throw new Error(issue)
  if (!validSite(name)) throw new Error('请输入站点域名，如 example.com、*.example.com 或 localhost。')
  const slug = name.replace('*', 'wildcard').replace(/[^a-z0-9._-]/g, '-').slice(0, 42)
  const lid = listenerId.value || unused(protocol.value + '-' + port.value, cfg.listeners)
  const listenersNext = [...cfg.listeners]
  if (!listenerId.value) {
    const listener: Listener = {
      id: lid, protocol: protocol.value, bind: bind.value.trim(), port: port.value, maxConnections: 0,
      certificateIds: protocol.value === 'https' && certificateId.value ? [certificateId.value] : [],
    }
    const error = checkListener(listener, cfg)
    if (error) throw new Error(error)
    if (listener.protocol === 'https' && !cfg.certificates.some(c => c.id === certificateId.value)) {
      throw new Error('所选证书已变更，请重新选择。')
    }
    listenersNext.push(listener)
  } else if (!listeners.value.some(l => l.id === lid)) {
    throw new Error('所选监听已变更，请重新选择。')
  }
  if (cfg.routes.some(r => r.listenerId === lid && r.host.toLowerCase().replace(/\.$/, '') === name)) {
    throw new Error('此域名已绑定所选监听，请在该站点下添加或修改路由。')
  }
  const routes = [...cfg.routes]
  const servicesNext = [...cfg.services]
  function add(tag: string, pathPrefix: string, changes: Partial<Route>) {
    routes.push({
      id: unused(slug + '-' + tag, routes), listenerId: lid, host: name, pathPrefix, note: note.value.trim(),
      methods: [], headers: {}, query: {}, priority: 0, action: 'proxy', serviceId: '',
      stripPrefix: false, mount: '', spa: false, redirect: '', policyIds: [], idleSeconds: 0,
      ...changes,
    })
  }
  if (files.value) {
    const folder = mount.value.trim()
    if (!folder || /[\\:\0]/.test(folder) || folder.split('/').some(s => !s || s.startsWith('.'))) {
      throw new Error('请填写 sites 下的相对目录，如 portal 或 team/portal。')
    }
    add('web', '/', { action: 'static', mount: folder, spa: spa.value })
    add('assets', '/assets', { action: 'static', mount: folder })
  }
  if (proxy.value) {
    const path = files.value ? prefix.value.trim() : '/'
    if (files.value && (!/^\/[a-zA-Z0-9_~-][a-zA-Z0-9_.~-]*(\/[a-zA-Z0-9_~-][a-zA-Z0-9_.~-]*)*$/.test(path)
      || /^\/assets(?:\/|$)/.test(path))) {
      throw new Error('请填写独立的 API 前缀，如 /api 或 /v1/api。/assets 已保留给静态资源。')
    }
    const rewritePrefix = files.value && !strip.value ? replacement.value.trim() : ''
    if (rewritePrefix) {
      const error = checkPrefix(rewritePrefix)
      if (error) throw new Error('改写前缀 · ' + error)
    }
    const sid = serviceId.value || unused(slug + '-origin', cfg.services)
    if (!serviceId.value) {
      const service = newService(sid)
      const error = checkService(service, cfg)
      if (error) throw new Error(error)
      servicesNext.push(service)
    } else if (!services.value.some(s => s.id === sid)) {
      throw new Error('所选服务已变更，请重新选择。')
    }
    add(files.value ? 'api' : 'web', path, { serviceId: sid, stripPrefix: files.value && strip.value, rewritePrefix })
  }
  return { ...cfg, listeners: listenersNext, services: servicesNext, routes }
}

const plan = computed(() => {
  try { return { config: assemble(), error: '' } }
  catch (e) { return { config: null, error: (e as Error).message } }
})
const additions = computed(() => plan.value.config?.routes.slice(props.config.routes.length) ?? [])
const entrance = computed(() => plan.value.config?.listeners.find(l => l.id === additions.value[0]?.listenerId))

function save() {
  submitted.value = true
  if (plan.value.config) emit('save', plan.value.config)
}
</script>

<template>
  <form class="net-form net-compose" @submit.prevent="save">
    <div class="net-main">
      <div class="site-kinds" role="group" aria-label="网站类型">
        <button v-for="k in kinds" :key="k.id" type="button" :aria-pressed="kind === k.id"
                @click="kind = k.id">
          <component :is="k.icon" :size="18" aria-hidden="true"/>
          <span>{{ k.title }}<small>{{ k.detail }}</small></span>
          <CircleCheck v-if="kind === k.id" class="site-selected" :size="15" aria-hidden="true"/>
        </button>
      </div>
      <h3 class="net-subtitle"><Network :size="16"/>域名与入口</h3>
      <div class="net-grid">
        <label>网站域名
          <input v-model.trim="domain" required placeholder="app.example.com" spellcheck="false" maxlength="254" />
        </label>
        <label>入口监听
          <select v-model="listenerId">
            <option v-for="l in listeners" :key="l.id" :value="l.id">{{ l.id }} · {{ l.protocol.toUpperCase() }} {{ address(l.bind, l.port) }}</option>
            <option value="">＋ 新建监听</option>
          </select>
        </label>
      </div>
      <div v-if="host === '*'" class="net-note">此站点将接收该监听下所有未匹配其他域名的请求。</div>
      <div v-if="!listenerId" class="site-socket">
        <label>协议
          <select v-model="protocol" @change="changeProtocol">
            <option value="http">HTTP</option><option value="https">HTTPS</option>
          </select>
        </label>
        <label>绑定地址<input v-model.trim="bind" required placeholder="127.0.0.1" /></label>
        <label>端口<input v-model.number="port" required type="number" min="1" max="65535" /></label>
      </div>
      <div v-if="listenerId && listeners.find(l => l.id === listenerId)?.protocol === 'https'" class="net-note">
        复用 HTTPS 监听时将沿用原证书。请核对证书覆盖范围，必要时先为该监听绑定域名证书。
      </div>
      <div v-if="!listenerId && protocol === 'https'">
        <label v-if="config.certificates.length">入口证书
          <select v-model="certificateId" required>
            <option v-for="cert in config.certificates" :key="cert.id" :value="cert.id">{{ cert.id }}</option>
          </select>
        </label>
        <div v-else class="net-error">请先在证书管理中导入域名证书，再配置 HTTPS。</div>
      </div>
      <template v-if="files">
        <h3 class="net-subtitle"><Files :size="16"/>静态资源</h3>
        <div class="net-grid">
          <label>静态目录（相对 sites）<input v-model.trim="mount" required placeholder="portal/dist" /></label>
          <label class="net-check"><input v-model="spa" type="checkbox" />SPA 页面导航回退首页</label>
        </div>
      </template>
      <template v-if="proxy">
        <h3 class="net-subtitle"><Server :size="16"/>上游服务</h3>
        <div v-if="files" class="net-grid">
          <label>API 路径前缀<input v-model.trim="prefix" required placeholder="/api" /></label>
          <label class="net-check"><input v-model="strip" type="checkbox" />转发时去掉前缀</label>
        </div>
        <label v-if="files && !strip">改写前缀（可选）
          <input v-model.trim="replacement" placeholder="例如 /v1，留空保留原路径" spellcheck="false" />
        </label>
        <div class="net-grid">
          <label>回源服务
            <select v-model="serviceId">
              <option value="">＋ 用上游地址新建</option>
              <option v-for="s in services" :key="s.id" :value="s.id">{{ s.id }} · {{ s.protocol.toUpperCase() }}{{ s.note ? ' · ' + s.note : '' }}</option>
            </select>
          </label>
          <label v-if="!serviceId">上游地址<input v-model.trim="origin" type="url" required spellcheck="false" placeholder="http://orders:8080" /></label>
          <div v-if="selectedService" class="net-note site-note">{{ selectedService.note || '暂无服务备注' }}</div>
        </div>
        <label v-if="!serviceId" class="net-check"><input v-model="llm" type="checkbox" />为新服务启用 LLM 推理统计</label>
      </template>
      <label>
        <span class="site-label">备注 <small>{{ [...note].length }} / 512</small></span>
        <input v-model="note" :placeholder="proxy && !serviceId ? '用于新增路由和新服务' : '仅用于新增路由'" :aria-invalid="!!checkNote(note)" />
      </label>
    </div>
    <aside class="net-rail">
      <h3><RouteIcon :size="16"/>站点预览</h3>
      <div class="site-plan" aria-live="polite">
        <div class="site-entrance">
          <Globe2 :size="18" aria-hidden="true"/>
          <div>
            <b>{{ host || '待填写域名' }}</b>
            <code v-if="entrance">{{ entrance.protocol.toUpperCase() }} · {{ address(entrance.bind, entrance.port) }}</code>
            <small v-else>{{ listenerId || protocol.toUpperCase() + ' · 新建监听' }}</small>
          </div>
        </div>
        <ol v-if="plan.config">
          <li v-for="r in additions" :key="r.id">
            <div>
              <b><component :is="r.action === 'static' ? Files : ArrowRightLeft" :size="14"/>{{ r.pathPrefix }}</b>
              <code>{{ r.action === 'static' ? 'sites/' + r.mount : r.serviceId }}</code>
              <small v-if="r.stripPrefix">去掉路径前缀</small>
              <small v-else-if="r.rewritePrefix">改写前缀为 {{ r.rewritePrefix }}</small>
              <small v-else-if="r.spa">SPA 首页回退</small>
            </div>
          </li>
        </ol>
        <ol v-else>
          <li v-if="files"><div><b><Files :size="14"/>静态资源</b><code>{{ mount ? 'sites/'+mount : '待填写目录' }}</code></div></li>
          <li v-if="proxy"><div><b><ArrowRightLeft :size="14"/>反向代理</b><code>{{ serviceId || (origin ? '新建服务' : '待选择服务') }}</code></div></li>
        </ol>
      </div>
      <div v-if="plan.config" class="site-summary">
        <b><CircleCheck :size="15"/>新增 {{ additions.length }} 条路由</b>
        <span>{{ listenerId ? '复用监听' : '新增监听' }}{{ proxy ? (serviceId ? ' · 复用服务' : ' · 新增服务') : '' }}</span>
        <code v-if="kind === 'mixed'">{{ exampleRewrite(prefix, strip ? 'strip' : replacement ? 'replace' : 'keep', replacement) }}</code>
      </div>
      <p v-if="!listenerId" class="net-note">
        {{ bind === '127.0.0.1' || bind === '::1' ? '仅本机可访问。容器内如需映射到宿主机，请改用 0.0.0.0 并核对端口映射。' : '请确认地址与端口的开放范围。监听生效后仍需单独核对容器映射和网络策略。' }}
      </p>
      <p v-if="files" class="net-note">请预先挂载静态目录。/assets 下的文件缺失时返回 404。</p>
      <p class="net-note">{{ plan.config ? '保存后可在路由规则中调整匹配条件与访问策略。预览发布后生效。' : '填写站点信息后可预览具体路由。保存草案后仍需发布才能生效。' }}</p>
    </aside>
    <div class="net-foot">
      <div v-if="submitted && plan.error" class="net-error" role="alert">{{ plan.error }}</div>
      <button type="button" class="btn" @click="emit('cancel')">取消</button>
      <button type="submit" class="btn primary">保存到草案</button>
    </div>
  </form>
</template>

<style scoped>
.net-main { gap:12px }
.net-main .net-subtitle:not(:first-child) { padding-top:12px;margin-top:0 }
.net-rail { gap:12px }
.site-note { align-self: end; max-height: 58px; overflow: auto; overflow-wrap: anywhere; }

.site-kinds, .site-socket {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 9px;
}
.site-kinds button {
  display: flex;
  align-items: center;
  justify-content: flex-start;
  position: relative;
  gap: 10px;
  padding: 12px;
  background: transparent;
  color: inherit;
  font-size: 14px;
  font-weight: 600;
  line-height: 1.5;
  text-align: left;
  border-radius: 10px;
  border: 1px solid var(--net-stroke);
  transition: box-shadow .15s;
}
.site-kinds button:hover { border-color:#9eb9f0;box-shadow:0 2px 5px #2359ce0d }
.site-kinds button[aria-pressed="true"] {
  color: var(--net-accent);
  background: var(--net-tone);
  border-color: currentColor;
}
.site-selected { position:absolute;top:10px;right:10px }
.site-kinds small { display: block; font-size: 12px; font-weight: 450; opacity: .8; margin-top: 2px; }
.site-socket { grid-template-columns: 1fr 1.8fr 1fr; }
.site-label,.site-entrance,.site-plan b,.site-summary b { display:flex;align-items:center;gap:7px }
.site-label { justify-content:space-between }
.site-label small,.site-plan small,.site-plan code,.site-summary code { font-size:12px;color:var(--net-muted);font-weight:450 }
.site-entrance { padding:12px;gap:10px;background:linear-gradient(125deg,#edf4ff,#e4efff);border:1px solid #d7e7ff;color:var(--navy);border-radius:10px }
.site-entrance div,.site-plan li div,.site-summary { display:grid;gap:4px;min-width:0 }
.site-plan ol { margin:0;padding:0;list-style:none }
.site-plan li { padding:12px 0 0 22px;position:relative }
.site-plan li::before,.site-plan li::after { position:absolute;left:10px;content:"";width:12px }
.site-plan li::before { top:0;height:100%;border-left:1px solid #bdd0ea }
.site-plan li:last-child::before { height:32px }
.site-plan li::after { top:32px;border-bottom:1px solid #bdd0ea }
.site-plan li div { padding:10px 12px;border-radius:9px;border:1px solid var(--net-stroke);background:white;box-shadow:var(--shadow) }
.site-plan svg,.site-summary b { color:var(--net-accent) }
.site-summary { border-top:1px solid #dfe9f7;padding-top:14px;gap:7px }
.site-summary code { background:#eef3fc;padding:8px;border-radius:7px }
.net-foot .net-error { flex:1 1 230px;margin-right:auto }
@media(max-width:620px) {
  .site-kinds button { flex-direction:column;justify-content:center;gap:5px;text-align:center;padding:10px 4px }
  .site-selected { display:none }
}

@media (max-width: 480px) {
  .site-kinds button { font-size: 13px; padding: 9px 3px; text-align: center; }
  .site-kinds small { display: none; }
  .site-socket { grid-template-columns: 1fr 1fr; }
  .site-socket label:nth-child(2) { grid-column: 1 / -1; grid-row: 1; }
}
</style>
