<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import {
  ArrowRight, ChevronLeft, ChevronRight, CirclePlay, Globe2, Layers3, Network, Pencil,
  Plus, Route as RouteIcon, Search, Server, Trash2, X,
} from 'lucide-vue-next'
import type { Config, Context, Listener, Route, Service } from '../types'
import ListenerForm from '../components/net/ListenerForm.vue'
import ServiceForm from '../components/net/ServiceForm.vue'
import RouteForm from '../components/net/RouteForm.vue'
import SimForm from '../components/net/SimForm.vue'
import SiteWizard from '../components/net/SiteWizard.vue'
import { address, collectSites, describeTarget, routeBehavior } from '../components/net/resources'
import '../components/net/forms.css'

const props = defineProps<{ctx: Context}>()
const section = {
  sites: {
    singular:'站点', icon:Globe2, columns:['域名','入口','处理方式','路由'],
    description:'在同一域名发布静态站点、后端 API，或同时托管两者。'
  },
  routes: {
    singular:'路由', icon:RouteIcon, columns:['路由备注 / 标识','监听器','匹配规则','目标'],
    description:'将请求、连接或数据报分配到指定服务、目录或跳转地址。'
  },
  services: {
    singular:'服务', icon:Server, columns:['服务备注 / 标识','回源协议','上游节点','引用路由'],
    description:'配置可跨站点共享的上游节点、权重和故障转移。'
  },
  listeners: {
    singular:'监听器', icon:Network, columns:['标识','协议','绑定地址','关联路由'],
    description:'配置网关的网络入口。容器端口映射需在宿主机管理。'
  }
}
type Page = keyof typeof section
type Panel = Page | 'simulate' | 'details' | 'remove'
interface Row {
  id:string
  name:string
  note?:string
  llm?:boolean
  limits?:string
  targetNote?:string
  protocol:string
  firstHint:string
  secondHint:string
  label:string
  sublabel:string
  end:string
  endHint:string
  routes:Route[]
}
const actionName: Record<string,string> = {static:'静态目录', proxy:'代理', redirect:'重定向'}
const page = computed(() => props.ctx.page as Page)
const meta = computed(() => section[page.value])
const config = computed(() => props.ctx.config)
const serviceLookup = computed(() => new Map(config.value.services.map(s => [s.id,s])))
const allowed = computed(() => props.ctx.role !== 'viewer')
const search = ref('')
const protocol = ref('')
const group = ref(1)
const size = 20
const dialog = ref<HTMLDialogElement>()
const panel = ref<Panel>()
const selected = ref<Row>()
const route = ref<Route>()
const service = computed(() => config.value.services.find(s => s.id === selected.value?.id))
const listener = computed(() => config.value.listeners.find(l => l.id === selected.value?.id))
const panelIcon = computed(() => {
  const type = panel.value
  if (!type || type === 'details') return meta.value.icon
  if (type === 'simulate') return CirclePlay
  if (type === 'remove') return Trash2
  return section[type].icon
})
const panelTitle = computed(() => {
  if (!panel.value) return ''
  if (panel.value === 'details') return selected.value?.name
  if (panel.value === 'remove') return '移除' + meta.value.singular
  if (panel.value === 'simulate') return '路由试算'
  return ((panel.value === 'routes' ? route.value : selected.value) ? '编辑' : '新建') + section[panel.value].singular
})

function siteNotes(routes: Route[]) {
  const notes = new Set<string>()
  for (const r of routes) {
    const note = r.note?.trim()
    if (note) notes.add(note)
    if (notes.size === 3) break
  }
  return [...notes].join(' · ')
}

function uses(routes: Route[]) {
  return {
    routes, end:routes.length ? routes.length + ' 条路由' : '未关联',
    endHint:routes.slice(0, 3).map(r => r.id).join(' · ') + (routes.length > 3 ? ' …' : '')
  }
}

const rows = computed<Row[]>(() => {
  const { routes, listeners, services } = config.value
  if (page.value === 'sites') {
    return collectSites(config.value).map(site => ({
      id:site.id, name:site.host, protocol:site.listener.protocol, firstHint:site.listener.id,
      note:siteNotes(site.routes),
      secondHint:address(site.listener.bind, site.listener.port),
      label:[...new Set(site.routes.map(r => actionName[r.action]))].join(' + '),
      sublabel:site.routes.map(r => r.pathPrefix || '/').join(' · '),
      ...uses(site.routes),
    }))
  }
  if (page.value === 'routes') {
    const byId = new Map(listeners.map(l => [l.id,l]))
    return routes.map(r => {
      const protocol = byId.get(r.listenerId)?.protocol || ''
      const http = ['http','https'].includes(protocol)
      const conditions = Object.keys(r.headers).length + Object.keys(r.query).length
      return {
        id:r.id, name:r.id, note:r.note?.trim(), firstHint:http ? '优先级 ' + r.priority : '', protocol, secondHint:r.listenerId,
        targetNote:serviceLookup.value.get(r.serviceId)?.note?.trim(),
        llm:serviceLookup.value.get(r.serviceId)?.llm,
        label:http ? (r.host || '*') + (r.pathPrefix || '/') : protocol === 'tls' ? 'SNI ' + (r.host || '*') : '按端口',
        sublabel:http ? (r.methods.join(' · ') || '所有方法') + (conditions ? ' · ' + conditions + ' 个条件' : '') : '',
        end:describeTarget(r), endHint:routeBehavior(r),
        routes:[r]
      }
    })
  }
  const refs = new Map<string, Route[]>()
  for (const r of routes) {
    const id = page.value === 'services' ? r.serviceId : r.listenerId
    if (!refs.has(id)) refs.set(id, [])
    refs.get(id)!.push(r)
  }
  if (page.value === 'services') return services.map(s => ({
    id:s.id, name:s.id, note:s.note?.trim(), llm:s.llm, protocol:s.protocol, firstHint:s.endpoints.length + ' 个节点', secondHint:s.serverName,
    limits:[s.allowIps?.length && '白名单 ' + s.allowIps.length, s.denyIps?.length && '黑名单 ' + s.denyIps.length].filter(Boolean).join(' · '),
    label:s.endpoints.map(e => address(e.host,e.port)).join(' · '),
    sublabel:s.healthPath ? '探活 ' + s.healthPath : '',
    ...uses(refs.get(s.id) || [])
  }))
  return listeners.map(l => ({
    id:l.id, name:l.id, protocol:l.protocol, firstHint:l.maxConnections ? '上限 ' + l.maxConnections : '默认上限',
    secondHint:l.protocol === 'tls' ? 'SNI 透传' : '', label:address(l.bind,l.port),
    sublabel:l.certificateIds.join(' · '), ...uses(refs.get(l.id) || [])
  }))
})
const protoList = computed(() => [...new Set(rows.value.map(r => r.protocol))].sort())
const filtered = computed(() => {
  const q = search.value.trim().toLowerCase()
  return rows.value.filter(r => (!protocol.value || r.protocol === protocol.value)
    && (!q || [r.name, r.note, r.targetNote, r.llm ? '推理服务 LLM' : '', r.limits, r.firstHint, r.secondHint,
      r.label, r.sublabel, r.end, r.endHint].some(v => v?.toLowerCase().includes(q))
      || r.routes.some(rule => [rule.id, rule.note, describeTarget(rule), serviceLookup.value.get(rule.serviceId)?.note]
        .some(v => v?.toLowerCase().includes(q)))))
})
const pages = computed(() => Math.max(1, Math.ceil(filtered.value.length / size)))
const visible = computed(() => filtered.value.slice((group.value-1)*size, group.value*size))
const blocked = computed(() => ['listeners','services'].includes(page.value) && !!selected.value?.routes.length)
function close() {
  dialog.value?.close()
  panel.value = undefined
  selected.value = undefined
  route.value = undefined
}
function clearFilters() { search.value = ''; protocol.value = ''; group.value = 1 }
watch(page, () => {close(); clearFilters()})
watch([search, protocol], () => group.value = 1)
watch(pages, n => group.value = Math.min(group.value,n))
watch(protoList, list => { if (!list.includes(protocol.value)) protocol.value = '' })

async function open(view: Panel, row?: Row, rule?: Route) {
  selected.value = row
  route.value = rule || (page.value === 'routes' ? row?.routes[0] : undefined)
  panel.value = view
  await nextTick()
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
  dialog.value?.scrollTo(0,0)
}
function save(next: Config) {
  if (!allowed.value) return
  props.ctx.config = next
  close()
  props.ctx.toast('草案已更新，预览发布后生效。','success')
}
function upsert<T extends {id:string}>(items:T[], value:T) {
  return items.some(item => item.id===value.id)
    ? items.map(item=>item.id===value.id ? value : item) : [...items,value]
}
function saveService(value:Service) {save({...config.value,services:upsert(config.value.services,value)})}
function saveListener(value:Listener) {save({...config.value,listeners:upsert(config.value.listeners,value)})}
function saveRoute(value:Route) {save({...config.value,routes:upsert(config.value.routes,value)})}
function remove() {
  if (!selected.value || blocked.value) return
  const id = selected.value.id
  const current = config.value
  if (page.value === 'services') return save({...current, services:current.services.filter(s => s.id !== id)})
  if (page.value === 'listeners') return save({...current, listeners:current.listeners.filter(l => l.id !== id)})
  const ids = new Set(selected.value.routes.map(r => r.id))
  save({...current, routes:current.routes.filter(r => !ids.has(r.id))})
}
</script>

<template>
  <div v-if="meta" class="net-area">
    <div class="net-title">
      <p><span class="net-total">{{ rows.length }} {{ page==='routes' ? '条' : '个' }}{{ meta.singular }}</span>{{ meta.description }}</p>
      <div class="net-buttons">
        <button v-if="page === 'routes' || page === 'sites'" type="button" class="btn"
          :disabled="!config.listeners.length" @click="open('simulate')">
          <CirclePlay :size="16"/> 路由试算
        </button>
        <button v-if="allowed" type="button" class="btn primary" @click="open(page)">
          <Plus :size="16"/> 新建{{ meta.singular }}
        </button>
      </div>
    </div>

    <div class="net-panel">
      <div v-if="rows.length" class="net-tools">
        <div class="net-search">
          <Search :size="16"/>
          <input v-model="search" type="search" placeholder="搜索备注、标识、地址或关联资源" :aria-label="'搜索'+meta.singular">
        </div>
        <span v-if="protocol || search" class="net-matches" aria-live="polite">{{ filtered.length }} 项匹配</span>
        <select v-model="protocol" aria-label="筛选协议">
          <option value="">全部协议</option>
          <option v-for="p in protoList" :key="p" :value="p">{{ p.toUpperCase() }}</option>
        </select>
      </div>
      <div v-if="!visible.length" class="net-empty">
        <div class="net-motif"><component :is="rows.length ? Search : meta.icon" :size="28" stroke-width="1.6"/></div>
        <h3>{{ rows.length ? '没有匹配的结果' : '暂无'+meta.singular }}</h3>
        <p v-if="rows.length">换个关键词，或清除协议筛选。</p>
        <p v-else-if="!allowed">配置发布后，对应{{ meta.singular }}将在这里显示。</p>
        <p v-else-if="page === 'sites'">从一个域名开始。向导会将你的选择转换为监听器、服务和路由。</p>
        <p v-else-if="page === 'routes' && !config.listeners.length">先创建接收流量的监听器，或使用站点向导一起配置。</p>
        <p v-else-if="page === 'services'">填写 IP 或域名，将多个后端合并到一个服务中。</p>
        <p v-else-if="page === 'listeners'">为网站选择 HTTP 或 HTTPS，为其他应用选择 TCP、UDP 或 TLS 透传。</p>
        <p v-else>选择入口，设置匹配条件，再指定流量的去向。</p>
        <button v-if="rows.length" class="btn" @click="clearFilters">清除筛选</button>
        <button v-else-if="allowed && page === 'routes' && !config.listeners.length" class="btn" @click="open('listeners')">
          新建监听器 <ArrowRight :size="14"/>
        </button>
        <button v-else-if="allowed" class="btn" @click="open(page)">
          {{ page === 'sites' ? '启动站点向导' : '添加第一个'+meta.singular }} <ArrowRight :size="14"/>
        </button>
      </div>
      <div v-else class="net-table">
        <table>
          <thead><tr>
            <th scope="col" v-for="column in meta.columns" :key="column">{{ column }}</th>
            <th scope="col">操作</th>
          </tr></thead>
          <tbody>
            <tr v-for="row in visible" :key="row.id">
              <td>
                <div class="net-id">
                  <span class="net-id-symbol"><component :is="meta.icon" :size="16" aria-hidden="true"/></span>
                  <div>
                    <button class="net-link" :title="row.note || row.name" @click="open('details',row)">{{ page==='sites' ? row.name : row.note || row.name }}</button>
                    <small v-if="row.note" class="net-secondary" :title="page==='sites' ? row.note : row.name">{{ page==='sites' ? row.note : row.name }}</small>
                    <small>{{ row.firstHint }}</small>
                  </div>
                </div>
              </td>
              <td>
                <span class="net-protocol" :class="'net-'+row.protocol">{{ row.protocol.toUpperCase() }}</span>
                <span v-if="row.llm" class="net-protocol net-llm" title="推理服务单独统计">推理</span>
                <small :title="row.secondHint">{{ row.secondHint }}</small>
                <small v-if="row.limits" :title="row.limits">{{ row.limits }}</small>
              </td>
              <td :data-label="meta.columns[2]">
                <span class="net-val" :title="row.label">{{ row.label }}</span>
                <small :title="row.sublabel">{{ row.sublabel }}</small>
              </td>
              <td :data-label="meta.columns[3]">
                <span v-if="row.targetNote" class="net-val" :title="row.targetNote">{{ row.targetNote }}</span>
                <span class="net-val" :class="{'net-secondary':row.targetNote}" :title="row.end">{{ row.end }}</span>
                <small :title="row.endHint">{{ row.endHint }}</small>
              </td>
              <td><div class="net-actions">
                <button class="net-icon" aria-label="查看详情" title="查看详情" @click="open('details',row)"><Layers3 :size="16"/></button>
                <button v-if="page==='routes'||page==='sites'" class="net-icon" aria-label="试算" title="试算" @click="open('simulate',row,row.routes[0])">
                  <CirclePlay :size="16"/>
                </button>
                <button v-if="allowed && page!=='sites'" class="net-icon" aria-label="编辑" title="编辑" @click="open(page,row)">
                  <Pencil :size="15"/>
                </button>
                <button v-if="allowed" class="net-icon net-red" aria-label="移除" title="移除" @click="open('remove',row)"><Trash2 :size="15"/></button>
              </div></td>
            </tr>
          </tbody>
        </table>
      </div>
      <div v-if="filtered.length > size" class="net-pages">
        <span>共 {{ filtered.length }} 项</span>
        <button class="net-icon" aria-label="上一页" :disabled="group <= 1" @click="group--"><ChevronLeft :size="15"/></button>
        {{ group }} / {{ pages }}
        <button class="net-icon" aria-label="下一页" :disabled="group >= pages" @click="group++"><ChevronRight :size="15"/></button>
      </div>
    </div>

    <dialog ref="dialog" class="net-dialog" aria-labelledby="net-dialog-heading" @cancel.prevent="close">
      <div class="net-dialog-head">
        <h2 id="net-dialog-heading">
          <span class="net-heading-icon" :class="{alert:panel==='remove'}">
            <component :is="panelIcon" :size="17" aria-hidden="true"/>
          </span>
          {{ panelTitle }}
        </h2>
        <button type="button" class="net-icon" aria-label="关闭" @click="close"><X :size="18"/></button>
      </div>
      <SiteWizard v-if="panel==='sites'" :config="config" @save="save" @cancel="close"/>
      <ServiceForm v-else-if="panel==='services'" :config="config" :initial="service" @save="saveService" @cancel="close"/>
      <ListenerForm v-else-if="panel==='listeners'" :config="config" :initial="listener" @save="saveListener" @cancel="close"/>
      <RouteForm v-else-if="panel==='routes'" :ctx="ctx" :initial="route" :site="page==='sites' ? selected?.routes[0] : undefined" @save="saveRoute" @cancel="close"/>
      <SimForm v-else-if="panel==='simulate'" :ctx="ctx" :initial="route" @cancel="close"/>
      <div v-else-if="panel==='details' && selected" class="net-form">
        <strong v-if="selected.note" class="net-full-note">{{ selected.note }}</strong>
        <div class="net-snapshot">
          <b>{{ selected.protocol.toUpperCase() }}</b>
          <span>{{ selected.secondHint }}</span>
          <span>{{ selected.firstHint }}</span>
          <span>{{ selected.label }}</span>
          <span v-if="selected.llm">推理服务</span>
        </div>
        <div v-if="page==='services' && service" class="net-refs">
          <div v-if="service.allowIps?.length || service.denyIps?.length" class="net-ip-detail">
            <strong>IP 访问控制</strong>
            <div>白名单　{{ service.allowIps?.join('、') || '允许黑名单外的来源' }}</div>
            <div>黑名单　{{ service.denyIps?.join('、') || '未配置' }}</div>
          </div>
          <div v-for="node in service.endpoints" :key="address(node.host,node.port)" class="net-ref">
            <b>{{ address(node.host,node.port) }}</b>
            <span>{{ node.backup ? '备用' : '主节点' }} · 权重 {{ node.weight || 1 }}</span>
          </div>
        </div>
        <div v-if="page==='listeners' && listener?.certificateIds.length">绑定证书　{{ listener.certificateIds.join('、') }}</div>
        <div class="net-refs">
          <strong>关联路由 · {{ selected.routes.length }}</strong>
          <div v-for="r in selected.routes" :key="r.id" class="net-ref">
            <div>
              <b>{{ r.id }}</b>
              <p v-if="r.note && !(page === 'routes' && r.id === selected.id)" class="net-full-note">{{ r.note }}</p>
              <p>{{ r.host || r.pathPrefix ? r.host + r.pathPrefix : r.listenerId }} · {{ routeBehavior(r) }} → {{ describeTarget(r) }}</p>
              <p v-if="page!=='services' && serviceLookup.get(r.serviceId)?.note">服务备注　{{ serviceLookup.get(r.serviceId)?.note }}</p>
              <small v-if="r.policyIds.length">策略　{{ r.policyIds.join('、') }}</small>
            </div>
            <div class="net-actions">
              <button class="net-icon" type="button" title="试算" aria-label="试算" @click="open('simulate',selected,r)"><CirclePlay :size="16"/></button>
              <button v-if="allowed" class="net-icon" type="button" title="编辑路由" aria-label="编辑路由" @click="open('routes',selected,r)"><Pencil :size="15"/></button>
            </div>
          </div>
        </div>
        <div class="net-foot">
          <button class="btn" @click="close">关闭</button>
          <button v-if="allowed && page==='sites'" class="btn primary" @click="open('routes', selected)">新增路由</button>
          <button v-else-if="allowed" class="btn primary" @click="open(page,selected)">编辑{{ meta.singular }}</button>
        </div>
      </div>
      <div v-else-if="panel==='remove' && selected" class="net-form">
        <div v-if="blocked">
          <b>{{ selected.name }}</b> 仍被 {{ selected.routes.length }} 条路由使用，请先解除关联。
          <p class="net-note">{{ selected.routes.map(r => r.id).join('、') }}</p>
        </div>
        <template v-else>
          <div>确认从草案中移除 <strong>{{ selected.name }}</strong>？</div>
          <p v-if="selected.note" class="net-full-note">{{ selected.note }}</p>
          <p v-if="page==='sites'" class="net-note">
            此操作移除 {{ selected.routes.length }} 条关联路由，保留监听器、服务、证书和静态文件。
          </p>
          <p v-else class="net-note">实际流量会在发布后切换。</p>
        </template>
        <div class="net-foot">
          <button class="btn" @click="close">取消</button>
          <button v-if="blocked" class="btn primary" @click="open('details',selected)">查看关联</button>
          <button v-else class="btn net-remove" @click="remove">确认移除</button>
        </div>
      </div>
    </dialog>
  </div>
</template>

<style scoped>
.net-title,.net-buttons,.net-tools,.net-actions,.net-pages { display:flex;gap:10px;align-items:center }
.net-title {
  flex-wrap:wrap;
  justify-content:space-between;
  gap:16px;
  margin-bottom:16px;
}
.net-title p { font-size:13px;line-height:1.65;color:var(--net-muted);margin-top:0 }
.net-total {
  background:var(--net-tone);
  border-radius:6px;
  font-weight:560;
  white-space:nowrap;
  min-width:24px;
  margin-right:10px;
  padding:3px 7px;
  color:var(--net-accent);
  font-size:13px;
  text-align:center;
  font-variant-numeric:tabular-nums;
}
.net-buttons { flex-wrap:wrap }
.net-panel {
  border:1px solid var(--net-stroke);
  border-radius:12px;
  box-shadow:var(--shadow);
  overflow:hidden;
  background:white;
}
.net-empty {
  display:flex;
  flex-direction:column;
  align-items:center;
  text-align:center;
  padding:76px 20px 90px;
  min-height:338px;
  background:radial-gradient(ellipse 240px 100px at 50% 31%,#e4efff80,transparent);
}
.net-motif {
  position:relative;
  display:grid;
  place-items:center;
  width:56px;
  height:56px;
  border:1px solid #d9e4fb;
  border-radius:17px;
  color:var(--net-accent);
  box-shadow:0 5px 15px #2359ce11;
  background:linear-gradient(165deg,#fff,#edf3ff);
}
.net-motif::before,.net-motif::after {
  content:"";
  width:62px;
  border-bottom:1px dashed #cbd8f0;
  position:absolute;
  left:-74px;
}
.net-motif::after { left:66px }
.net-empty h3 { font-weight:610;font-size:17px;margin-top:18px }
.net-empty p { color:var(--net-muted);font-size:13px;line-height:1.75;max-width:370px;margin:6px auto 20px }
.net-tools { padding:16px;border-bottom:1px solid var(--subline,#ebeff6) }
.net-matches { font-size:12px;color:var(--net-muted) }
.net-tools select { width:auto;min-width:102px }
.net-search { position:relative;flex:1;min-width:0;max-width:350px;margin-right:auto }
.net-search svg { position:absolute;top:50%;transform:translateY(-50%);left:11px;color:var(--net-muted) }
.net-search input[type=search] { padding-left:34px }
.net-table { overflow-x:auto }
.net-table table { width:100%;min-width:715px;table-layout:fixed;border-collapse:collapse }
.net-table :is(th,td) { height:auto;padding:15px 17px;vertical-align:middle;text-align:left;line-height:1.5;font-size:13px }
.net-table th { background:#f8fafe;font-size:12px;font-weight:520;color:var(--net-muted);padding-block:11px }
.net-table th:first-child { width:25% }
.net-table th:nth-child(2) { width:16% }
.net-table th:nth-child(3) { width:26% }
.net-table th:last-child { text-align:right;width:160px }
.net-table td { border-top:1px solid var(--subline,#ebeff6) }
.net-table tr:last-child td { border-bottom:0 }
.net-table tbody tr:hover { background:var(--hover,#f6f9ff) }
.net-table :is(small,.net-val,.net-link) {
  display:block;
  max-width:100%;
  white-space:nowrap;
  text-overflow:ellipsis;
  overflow:hidden;
}
.net-table small { margin-top:4px;font-size:12px;color:var(--net-muted) }
.net-table small:empty { display:none }
.net-link { color:var(--text);font-size:14px;font-weight:600;border:0;padding:0;background:none }
.net-id { display:flex;align-items:center;gap:11px }
.net-id > div { min-width:0 }
.net-id-symbol { display:grid;place-items:center;width:31px;height:31px;flex:none;border-radius:9px;background:var(--net-tone);color:var(--net-accent) }
.net-link:hover { color:var(--net-accent);text-decoration:underline;text-underline-offset:3px }
.net-protocol {
  display:inline-block;
  font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;
  font-size:11px;
  font-weight:650;
  letter-spacing:.02em;
  color:#305da8;
  background:#edf3ff;
  border-radius:5px;
  padding:3px 7px;
}
.net-https,.net-tls { color:#244cb1;background:#e8eeff }
.net-tcp,.net-h2c { color:#45527a;background:#edf1fa }
.net-udp { color:#654cae;background:#f2effe }
.net-llm { margin-left:4px;color:#6845ae;background:#f3efff }
.net-table .net-secondary { font-size:12px;color:#485d80;margin-top:3px }
.net-full-note { white-space:pre-wrap;overflow-wrap:anywhere;max-height:120px;overflow-y:auto }
.net-ip-detail { display:grid;gap:5px;padding:12px 14px;border-radius:9px;background:var(--hover,#f6f9ff);font-size:13px }
.net-ip-detail div { max-height:140px;overflow:auto;color:var(--net-muted) }
.net-actions { gap:2px;justify-content:flex-end }
.net-pages { justify-content:flex-end;padding:9px 16px;font-size:13px;border-top:1px solid var(--net-stroke) }
.net-pages span { margin-right:auto;color:var(--net-muted) }
@media(max-width:1130px) {
  .net-table :is(th,td) { padding-inline:12px }
  .net-table th:last-child { width:150px }
  .net-id-symbol { display:none }
}
@media(max-width:760px) {
  .net-title { gap:12px }
  .net-tools { padding:12px;flex-wrap:wrap }
  .net-tools select { min-width:88px }
  .net-matches { order:3;width:100% }
  .net-table table,.net-table tbody { display:block;min-width:0 }
  .net-table thead { position:absolute;width:1px;height:1px;overflow:hidden;clip-path:inset(50%) }
  .net-table tbody tr {
    display:grid;
    grid-template-columns:minmax(0,1fr) minmax(92px,0.6fr);
    gap:12px;
    align-items:start;
    padding:15px;
  }
  .net-table tr td { min-width:0;padding:0;border:0 }
  .net-table td:nth-child(2) { text-align:right }
  .net-table td[data-label] { grid-column:1/-1;display:grid;grid-template-columns:70px minmax(0,1fr);column-gap:8px }
  .net-table td[data-label]::before { content:attr(data-label);grid-column:1;grid-row:1/3;align-self:start;color:var(--net-muted);font-size:12px;line-height:1.7 }
  .net-table td[data-label] > * { grid-column:2 }
  .net-table td:last-child { grid-column:1/-1 }
  .net-id-symbol { display:grid }
  .net-actions { gap:8px }
  .net-actions .net-icon { width:36px;height:36px;background:var(--hover,#f6f9ff) }
  .net-empty { min-height:290px;padding:56px 18px }
}
@media(max-width:410px) {
  .net-tools select { min-width:84px;padding-inline:6px }
  .net-search input[type=search] { padding-right:5px }
  .net-table td:nth-child(1) .net-id-symbol { display:none }
}
</style>
