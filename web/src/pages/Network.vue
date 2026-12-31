<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'
import {
  ArrowDown, ArrowRight, ArrowRightLeft, ArrowUp, ArrowUpDown, BrainCircuit, ChevronLeft, ChevronRight,
  CirclePlay, CopyPlus, CornerUpRight, Files, GitMerge, Globe2, Layers3, Network, Pencil, ShieldCheck,
  Plus, Route as RouteIcon, Search, Server, Trash2, X,
} from 'lucide-vue-next'
import type { AiTarget, Config, Context, Listener, Policy, Route, Service } from '../types'
import ListenerForm from '../components/net/ListenerForm.vue'
import ServiceForm from '../components/net/ServiceForm.vue'
import RouteForm from '../components/net/RouteForm.vue'
import SimForm from '../components/net/SimForm.vue'
import SourceList from '../components/net/SourceList.vue'
import TrafficSplit from '../components/net/TrafficSplit.vue'
import SiteWizard from '../components/net/SiteWizard.vue'
import SiteInsight from '../components/net/SiteInsight.vue'
import { hostSummary } from '../components/net/ServiceLifecycle'
import { address, collectSites, describeTarget, httpService, resourceLinks, routeBehavior, type Site } from '../components/net/resources'
import '../components/net/forms.css'

const props = defineProps<{ctx: Context, published?: Config}>()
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
type Panel = Page | 'simulate' | 'details' | 'copy' | 'remove'
interface Row {
  id:string
  site?:Site
  name:string
  note?:string
  llm?:boolean
  limits?:string
  paths?:string[]
  protected?:boolean
  trusted?:boolean
  targetNote?:string
  protocol:string
  firstHint:string
  secondHint:string
  label:string
  sublabel:string
  end:string
  endHint:string
  routes:Route[]
  targets:AiTarget[]
}
const actionName: Record<string,string> = {proxy:'代理', static:'静态目录', redirect:'重定向', ai:'AI 网关', aggregate:'JSON 聚合'}
const actionIcon: Record<string,typeof Globe2> = {proxy:ArrowRightLeft, static:Files, redirect:CornerUpRight, ai:BrainCircuit, aggregate:GitMerge}
const page = computed(() => props.ctx.page as Page)
const meta = computed(() => section[page.value])
const config = computed(() => props.ctx.config)
const serviceLookup = computed(() => new Map(config.value.services.map(s => [s.id,s])))
const allowed = computed(() => props.ctx.role !== 'viewer')
const search = ref('')
const protocol = ref('')
const scope = ref('')
const sort = ref(-1)
const descending = ref(false)
const byName = new Intl.Collator('zh-CN',{numeric:true,sensitivity:'base'})
const group = ref(1)
const inventory = ref<HTMLElement>()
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
  if (type === 'copy') return CopyPlus
  if (type === 'simulate') return CirclePlay
  if (type === 'remove') return Trash2
  return section[type].icon
})
const panelTitle = computed(() => {
  if (!panel.value) return ''
  if (panel.value === 'details') return selected.value?.name
  if (panel.value === 'copy') return '复制站点'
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
  const links = resourceLinks(config.value)
  if (page.value === 'sites') {
    return collectSites(config.value).map(site => ({
      site, id:site.id, name:site.host, protocol:site.listener.protocol, firstHint:site.listener.id,
      note:siteNotes(site.routes), targets:site.routes.flatMap(r => links.byRoute.get(r.id) || []),
      secondHint:address(site.listener.bind, site.listener.port),
      label:[...new Set(site.routes.map(r => actionName[r.action]))].join(' + '),
      sublabel:site.routes.map(r => (r.exactPath ? '精确 ' : '') + (r.pathPrefix || '/')).join(' · '),
      ...uses(site.routes),
    }))
  }
  if (page.value === 'routes') {
    const byId = new Map(listeners.map(l => [l.id,l]))
    return routes.map(r => {
      const protocol = byId.get(r.listenerId)?.protocol || ''
      const http = ['http','https'].includes(protocol)
      const targets = links.byRoute.get(r.id) || []
      const conditions = Object.keys(r.headers).length + Object.keys(r.query).length
      return {
        id:r.id, name:r.id, note:r.note?.trim(), firstHint:http ? (r.requestId ? '请求 ID · ' : '') + '优先级 ' + r.priority : '', protocol, secondHint:r.listenerId,
        targetNote:serviceLookup.value.get(r.serviceId)?.note?.trim(),
        llm:serviceLookup.value.get(r.serviceId)?.llm || serviceLookup.value.get(r.canaryServiceId || '')?.llm,
        label:http ? (r.host || '*') + (r.pathPrefix || '/') : protocol === 'tls' ? 'SNI ' + (r.host || '*') : '按端口',
        sublabel:http ? (r.exactPath ? '精确路径 · ' : '路径前缀 · ') + (r.methods.join(' · ') || '所有方法') + (conditions ? ' · ' + conditions + ' 个条件' : '') : '',
        end:r.aggregate ? routeBehavior(r) : describeTarget(r), endHint:r.aggregate ? describeTarget(r) : r.action !== 'ai' ? routeBehavior(r)
          : targets.length ? new Set(targets.map(t => t.alias)).size + ' 个模型 · ' + targets.length + ' 个部署' : '待添加模型部署',
        routes:[r], targets
      }
    })
  }
  if (page.value === 'services') return services.map(s => ({
    id:s.id, name:s.id, note:s.note?.trim(), llm:s.llm, protocol:s.protocol, firstHint:s.endpoints.length + ' 个节点', secondHint:s.serverName,
    limits:[s.allowIps?.length && '白名单 ' + s.allowIps.length, s.denyIps?.length && '黑名单 ' + s.denyIps.length].filter(Boolean).join(' · '),
    label:s.endpoints.map(e => address(e.host,e.port)).join(' · '), paths:s.aggregatePaths,
    protected:!!(s.maxInFlight || s.responseIdleMs),
    sublabel:[s.aggregatePaths?.length && '聚合许可 ' + s.aggregatePaths.length + ' 项', s.endpoints.some(e=>e.drain) && '节点维护',
      s.maxInFlight && '并发 ' + s.maxInFlight, s.responseIdleMs && '空闲 ' + s.responseIdleMs + ' ms',
      hostSummary(s), s.healthPath && '探活 ' + s.healthPath].filter(Boolean).join(' · '),
    targets:links.byService.get(s.id) || [],
    ...uses([...(links.perService.get(s.id) || [])])
  }))
  return listeners.map(l => ({
    id:l.id, name:l.id, protocol:l.protocol, firstHint:l.maxConnections ? '上限 ' + l.maxConnections : '默认上限',
    trusted:!!l.trustedProxies?.length,
    secondHint:l.trustedProxies?.length ? '可信代理 ' + l.trustedProxies.length + ' 项' : l.protocol === 'tls' ? 'SNI 透传' : '', label:address(l.bind,l.port),
    sublabel:l.certificateIds.join(' · '), targets:[], ...uses(links.perListener.get(l.id) || [])
  }))
})
const protoList = computed(() => [...new Set(rows.value.map(r => r.protocol))].sort())
const matches = computed(() => {
  const q = search.value.trim().toLowerCase()
  return rows.value.filter(r => (!protocol.value || r.protocol === protocol.value)
    && (!q || [r.name, r.note, r.targetNote, r.protocol, r.llm ? '推理服务 LLM' : '', r.limits, r.firstHint, r.secondHint,
      r.label, r.sublabel, r.end, r.endHint].some(v => v?.toLowerCase().includes(q))
      || r.paths?.some(path => path.toLowerCase().includes(q))
      || r.targets.some(t => [t.id,t.model,t.alias,t.provider,t.serviceId,serviceLookup.value.get(t.serviceId)?.note]
        .some(v => v?.toLowerCase().includes(q)))
      || r.routes.some(rule => [rule.id, rule.note, rule.host, rule.pathPrefix, ...rule.policyIds, describeTarget(rule), serviceLookup.value.get(rule.serviceId)?.note,
        rule.canaryServiceId && '灰度分流', serviceLookup.value.get(rule.canaryServiceId || '')?.note]
        .some(v => v?.toLowerCase().includes(q))
        || rule.aggregate?.sources.some(s => [s.path,s.serviceId,serviceLookup.value.get(s.serviceId)?.note]
          .some(v => v?.toLowerCase().includes(q))))))
})
function inScope(row: Row, key: string) {
  if (!key) return true
  if (key === 'used') return !!row.routes.length
  if (key === 'unused') return !row.routes.length
  if (key === 'restricted') return !!row.limits
  if (key === 'protected') return row.protected
  if (key === 'permitted') return !!row.paths?.length
  if (key === 'trusted') return row.trusted
  if (key === 'inference') return row.llm || !!row.targets.length
  if (key === 'canary') return row.routes.some(r => !!r.canaryServiceId)
  return row.routes.some(r => r.action === key)
}
const tabs = computed(() => {
  const names:Record<string,string> = { '':'全部' }
  if (page.value === 'services' || page.value === 'listeners') {
    names.used = '已关联'
    names.unused = '未关联'
    if (page.value === 'services') {
      if (rows.value.some(r=>r.limits)) names.restricted = 'IP 限制'
      if (rows.value.some(r=>r.protected)) names.protected = '服务保护'
      if (rows.value.some(r=>r.paths?.length)) names.permitted = '聚合许可'
      if (rows.value.some(r=>inScope(r,'inference'))) names.inference = '推理'
    } else if (rows.value.some(r=>r.trusted)) names.trusted = '可信代理'
  } else {
    Object.assign(names,actionName)
    if (!rows.value.some(r=>inScope(r,'ai'))) delete names.ai
    if (!rows.value.some(r=>inScope(r,'aggregate'))) delete names.aggregate
  }
  if (rows.value.some(r=>inScope(r,'canary'))) names.canary = '灰度分流'
  return Object.entries(names).map(([key,title]) => ({key,title,count:matches.value.filter(r=>inScope(r,key)).length}))
})
const hasFilter = computed(() => !!(protocol.value || search.value || scope.value))
const filtered = computed(() => {
  const found = matches.value.filter(r => inScope(r,scope.value))
  if (sort.value === -1) return found
  function key(r: Row) {
    if (sort.value === 0) return page.value === 'sites' ? r.name : r.note || r.name
    if (sort.value === 1) return r.protocol
    if (sort.value === 2) return r.label
    return page.value === 'routes' ? r.targetNote || r.end : String(r.routes.length)
  }
  return found.sort((a,b) => (byName.compare(key(a),key(b)) || byName.compare(a.id,b.id)) * (descending.value ? -1 : 1))
})
function toggleSort(column:number) {
  if (sort.value !== column) {
    descending.value = false
    sort.value = column
  } else if (!descending.value) descending.value = true
  else sort.value = -1
  group.value = 1
}
const pages = computed(() => Math.max(1, Math.ceil(filtered.value.length / size)))
const visible = computed(() => filtered.value.slice((group.value-1)*size, group.value*size))
const byDeployment = computed(() => !!selected.value?.targets.length)
const blocked = computed(() => byDeployment.value || (['listeners','services'].includes(page.value) && !!selected.value?.routes.length))
function close() {
  dialog.value?.close()
  panel.value = undefined
  selected.value = undefined
  route.value = undefined
}
async function flip(delta:number) {
  group.value = Math.max(1,Math.min(pages.value,group.value + delta))
  await nextTick()
  const list = inventory.value
  if (list && list.getBoundingClientRect().top < 74) list.scrollIntoView({block:'start'})
}
function clearFilters() { search.value = ''; protocol.value = ''; scope.value = ''; group.value = 1 }
watch(page, () => {close(); clearFilters(); sort.value = -1})
watch([search, protocol, scope], () => group.value = 1)
watch(tabs, items => { if (!items.some(t=>t.key===scope.value)) scope.value='' })
watch(pages, n => group.value = Math.min(group.value,n))
watch(protoList, list => { if (!list.includes(protocol.value)) protocol.value = '' })

async function open(view: Panel, row?: Row, rule?: Route) {
  if (view==='routes' && !config.value.listeners.length) view='listeners'
  selected.value = row
  route.value = rule || (page.value === 'routes' ? row?.routes[0] : undefined)
  panel.value = view
  await nextTick()
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
  dialog.value?.scrollTo(0,0)
}
function save(next: Config, message='草案已更新，预览发布后生效。') {
  if (!allowed.value) return
  props.ctx.config = next
  close()
  props.ctx.toast(message,'success')
}
function upsert<T extends {id:string}>(items:T[], value:T) {
  return items.some(item => item.id===value.id)
    ? items.map(item=>item.id===value.id ? value : item) : [...items,value]
}
function saveService(value:Service) {save({...config.value,services:upsert(config.value.services,value)})}
function saveCopy(next:Config, message:string) {
  if (!allowed.value || panel.value !== 'copy') return
  const host = next.routes[config.value.routes.length]?.host
  if (!host) return
  save(next,message)
  clearFilters()
  search.value = host
}
function saveListener(value:Listener) {
  const first = page.value==='routes' && !config.value.listeners.length
  save({...config.value,listeners:upsert(config.value.listeners,value)})
  if (first) void open('routes')
}
function saveRoute(value:Route, policy?:Policy) {
  const incomplete = value.action === 'ai' && !config.value.aiTargets?.some(t => t.routeId === value.id)
  save({...config.value,routes:upsert(config.value.routes,value),
    policies:policy ? [...config.value.policies,policy] : config.value.policies},
    incomplete ? '已保存 AI 路由，请前往「AI 网关」添加模型部署后再发布。' : undefined)
}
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
      <p>{{ meta.description }}</p>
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

    <div ref="inventory" class="net-panel">
      <div v-if="rows.length" class="net-tools">
        <div class="net-scopes" role="group" :aria-label="meta.singular+'分组'">
          <button v-for="item in tabs" type="button" :key="item.key" :aria-pressed="scope===item.key"
            :disabled="!item.count && !!item.key && scope!==item.key" @click="scope=item.key">
            {{ item.title }}<span>{{ item.count }}</span>
          </button>
        </div>
        <div class="net-search">
          <Search :size="16"/>
          <input v-model="search" type="search" placeholder="搜索备注、标识或地址" title="也可搜索关联资源或模型别名" :aria-label="'搜索'+meta.singular">
        </div>
        <select v-model="protocol" aria-label="筛选协议">
          <option value="">全部协议</option>
          <option v-for="p in protoList" :key="p" :value="p">{{ p.toUpperCase() }}</option>
        </select>
      </div>
      <div v-if="!visible.length" class="net-empty">
        <div class="net-motif"><component :is="rows.length ? Search : meta.icon" :size="28" stroke-width="1.6"/></div>
        <h3>{{ rows.length ? '没有匹配的结果' : '暂无'+meta.singular }}</h3>
        <p v-if="rows.length">试试其他关键词，或清除分组与协议筛选。</p>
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
            <th scope="col" v-for="(column,i) in meta.columns" :key="column"
              :aria-sort="sort===i ? descending ? 'descending' : 'ascending' : 'none'">
              <button type="button" class="net-sort" @click="toggleSort(i)"
                :title="sort!==i ? '按'+column+'升序排列' : descending ? '恢复配置顺序' : '按'+column+'降序排列'">
                {{ column }}
                <component :is="sort!==i ? ArrowUpDown : descending ? ArrowDown : ArrowUp" :size="13" aria-hidden="true"/>
              </button>
            </th>
            <th scope="col">操作</th>
          </tr></thead>
          <tbody>
            <tr v-for="row in visible" :key="row.id">
              <td>
                <div class="net-id">
                  <span class="net-id-symbol" :class="page==='routes' ? 'kind-'+row.routes[0].action : ''">
                    <component :is="page==='routes' ? actionIcon[row.routes[0].action] : meta.icon" :size="17" aria-hidden="true"/>
                  </span>
                  <div>
                    <button class="net-link" :title="row.note || row.name" @click="open('details',row)">{{ page==='sites' ? row.name : row.note || row.name }}</button>
                    <small v-if="row.note" class="net-secondary" :title="page==='sites' ? row.note : row.name">{{ page==='sites' ? row.note : row.name }}</small>
                    <small v-if="page==='listeners'">{{ row.firstHint }}</small>
                  </div>
                </div>
              </td>
              <td>
                <span class="net-protocol" :class="'net-'+row.protocol">{{ row.protocol.toUpperCase() }}</span>
                <span v-if="row.llm" class="net-protocol net-llm" title="推理服务单独统计">推理</span>
                <span v-if="page==='sites'" class="net-listener" :title="row.firstHint">{{ row.firstHint }}</span>
                <small :title="row.secondHint">{{ row.secondHint }}</small>
                <small v-if="row.limits" class="net-limit" :title="row.limits"><ShieldCheck :size="12" aria-hidden="true"/> {{ row.limits }}</small>
              </td>
              <td :data-label="meta.columns[2]">
                <span class="net-val" :class="{'net-address':page!=='sites'}" :title="row.label">{{ row.label }}</span>
                <small v-if="page==='routes' || page==='services'" :title="[row.sublabel,row.firstHint].filter(Boolean).join(' · ')">{{ [row.sublabel,row.firstHint].filter(Boolean).join(' · ') }}</small>
                <small v-else :title="row.sublabel">{{ row.sublabel }}</small>
              </td>
              <td v-if="page==='routes' && row.routes[0].canaryServiceId && row.routes[0].canaryPercent" data-label="灰度分流">
                <TrafficSplit compact :primary="row.targetNote || row.routes[0].serviceId"
                  :canary="serviceLookup.get(row.routes[0].canaryServiceId)?.note || row.routes[0].canaryServiceId" :percent="row.routes[0].canaryPercent"/>
              </td>
              <td v-else :data-label="meta.columns[3]">
                <span v-if="row.targetNote" class="net-val" :title="row.targetNote">{{ row.targetNote }}</span>
                <button v-if="page==='routes' && row.routes[0].action==='ai'" class="net-link net-ai-link" @click="ctx.navigate('ai')">
                  AI 网关 <ArrowRight :size="13"/>
                </button>
                <span v-else-if="!row.targetNote" class="net-val" :class="{'muted':row.end==='未关联'}" :title="row.end">{{ row.end }}</span>
                <small v-if="row.targetNote" :title="row.end+' · '+row.endHint">{{ row.end }} · {{ row.endHint }}</small>
                <small v-else :class="{ 'net-query':page==='routes' && row.routes[0].redirectKeepQuery }" :title="row.endHint">{{ row.endHint }}</small>
              </td>
              <td><div class="net-actions">
                <button class="net-icon" aria-label="查看详情" title="查看详情" @click="open('details',row)"><Layers3 :size="16"/></button>
                <button v-if="page==='routes'||page==='sites'" class="net-icon" aria-label="试算" title="试算" @click="open('simulate',row,row.routes[0])">
                  <CirclePlay :size="16"/>
                </button>
                <button v-if="allowed && page!=='sites'" class="net-icon" aria-label="编辑" title="编辑" @click="open(page,row)">
                  <Pencil :size="15"/>
                </button>
                <button v-if="allowed && row.site" class="net-icon" aria-label="复制站点" title="复制站点" @click="open('copy',row)">
                  <CopyPlus :size="15"/>
                </button>
                <button v-if="allowed" class="net-icon net-red" aria-label="移除" title="移除" @click="open('remove',row)"><Trash2 :size="15"/></button>
              </div></td>
            </tr>
          </tbody>
        </table>
      </div>
      <div v-if="filtered.length" class="net-pages">
        <span aria-live="polite">{{ hasFilter ? '匹配' : '共' }} {{ filtered.length }} 项</span>
        <button v-if="hasFilter" type="button" @click="clearFilters">清除筛选 <X :size="12"/></button>
        <span class="spacer"/>
        <template v-if="pages > 1">
          <button class="net-icon" aria-label="上一页" :disabled="group <= 1" @click="flip(-1)"><ChevronLeft :size="15"/></button>
          {{ group }} / {{ pages }}
          <button class="net-icon" aria-label="下一页" :disabled="group >= pages" @click="flip(1)"><ChevronRight :size="15"/></button>
        </template>
        <span v-else>{{ ctx.dirty ? '草案 · 待发布' : '配置版本 v'+ctx.revision }}</span>
      </div>
    </div>

    <dialog ref="dialog" class="net-dialog" :class="{'net-wide':panel==='sites'||panel==='services'||panel==='routes'||panel==='copy'||panel==='details' && selected?.site}" aria-labelledby="net-dialog-heading" @cancel.prevent="close">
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
      <ServiceForm v-else-if="panel==='services'" :config="config" :initial="service" :ctx="ctx" :published="published" @save="saveService" @cancel="close"/>
      <ListenerForm v-else-if="panel==='listeners'" :config="config" :initial="listener" @save="saveListener" @cancel="close"/>
      <RouteForm v-else-if="panel==='routes'" :ctx="ctx" :initial="route" :site="page==='sites' ? selected?.routes[0] : undefined" @save="saveRoute" @cancel="close"/>
      <SimForm v-else-if="panel==='simulate'" :ctx="ctx" :initial="route" @cancel="close"/>
      <SiteInsight v-else-if="(panel==='details' || panel==='copy') && selected?.site"
        :ctx="ctx" :site="selected.site" :published="published" :copying="panel==='copy'"
        @edit="r=>open('routes',selected,r)" @simulate="r=>open('simulate',selected,r)"
        @copy="open('copy',selected)" @save="saveCopy" @cancel="close"/>
      <div v-else-if="panel==='details' && selected" class="net-form">
        <strong v-if="selected.note" class="net-full-note">{{ selected.note }}</strong>
        <div class="net-snapshot">
          <b>{{ selected.protocol.toUpperCase() }}</b>
          <span>{{ selected.secondHint }}</span>
          <span>{{ selected.firstHint }}</span>
          <span>{{ selected.label }}</span>
          <span v-if="selected.llm">推理服务</span>
          <span v-if="page==='services' && service && httpService(service)">{{ hostSummary(service) || '回源 Host · 目标节点' }}</span>
        </div>
        <div v-if="page==='services' && service" class="net-refs">
          <div v-if="service.aggregatePaths?.length" class="net-ip-detail">
            <strong>聚合许可 · {{ service.aggregatePaths.length }} 条精确路径</strong>
            <code v-for="path in service.aggregatePaths" :key="path">{{ path }}</code>
          </div>
          <div v-if="service.healthPath || service.attemptTimeoutMs" class="net-ip-detail">
            <strong>探活与超时</strong>
            <div v-if="service.healthPath">探活路径　{{ service.healthPath }}</div>
            <div v-if="service.healthHost">探活 Host　{{ service.healthHost }}</div>
            <div v-if="service.attemptTimeoutMs">单次尝试　{{ service.attemptTimeoutMs }} 毫秒</div>
          </div>
          <div v-if="selected.protected" class="net-ip-detail">
            <strong>服务保护</strong>
            <div>并发上限　{{ service.maxInFlight || '关闭' }}</div>
            <div>响应体空闲超时　{{ service.responseIdleMs ? service.responseIdleMs + ' 毫秒' : '关闭' }}</div>
          </div>
          <div v-if="service.allowIps?.length || service.denyIps?.length" class="net-ip-detail">
            <strong>IP 访问控制</strong>
            <div>白名单　{{ service.allowIps?.join('、') || '允许黑名单外的来源' }}</div>
            <div>黑名单　{{ service.denyIps?.join('、') || '未配置' }}</div>
          </div>
          <div v-for="node in service.endpoints" :key="address(node.host,node.port)" class="net-ref">
            <b>{{ address(node.host,node.port) }}</b>
            <span>{{ node.drain ? '维护中 · ' : '' }}{{ node.backup ? '备用' : '主节点' }} · 权重 {{ node.weight || 1 }}</span>
          </div>
        </div>
        <div v-if="page!=='listeners' && (selected.targets.length || selected.routes.some(r=>r.action==='ai'))" class="net-refs">
          <div class="net-models"><strong>模型部署 · {{ selected.targets.length }}</strong>
            <button type="button" @click="ctx.navigate('ai')">前往 AI 网关 <ArrowRight :size="14"/></button>
          </div>
          <p v-if="!selected.targets.length" class="net-note">添加模型部署后才能发布 AI 路由。</p>
          <div v-for="t in selected.targets" :key="t.id" class="net-ref">
            <b>{{ t.alias }} → {{ t.model }}</b><span>{{ t.id }} · {{ t.serviceId }}</span>
          </div>
        </div>
        <div v-if="page==='listeners' && listener?.certificateIds.length">绑定证书　{{ listener.certificateIds.join('、') }}</div>
        <div v-if="page==='listeners' && listener?.trustedProxies?.length" class="net-ip-detail">
          <strong>可信代理</strong>
          <div>{{ listener.trustedProxies.join('、') }}</div>
          <p class="net-note">仅这些代理传入的 X-Forwarded-For 用于判断来源 IP。</p>
        </div>
        <div class="net-refs">
          <strong>关联路由 · {{ selected.routes.length }}</strong>
          <div v-for="r in selected.routes" :key="r.id" class="net-ref">
            <div>
              <b>{{ r.id }}</b>
              <p v-if="r.note && !(page === 'routes' && r.id === selected.id)" class="net-full-note">{{ r.note }}</p>
              <p>{{ r.exactPath ? '精确路径 ' : '' }}{{ r.host || r.pathPrefix ? r.host + r.pathPrefix : r.listenerId }} · {{ routeBehavior(r) }} → {{ describeTarget(r) }}</p>
              <p v-if="page!=='services' && serviceLookup.get(r.serviceId)?.note">服务备注　{{ serviceLookup.get(r.serviceId)?.note }}</p>
              <p v-if="r.canaryServiceId && serviceLookup.get(r.canaryServiceId)?.note">灰度备注　{{ serviceLookup.get(r.canaryServiceId)?.note }}</p>
              <small v-if="r.requestId">生成请求 ID　</small>
              <small v-if="r.policyIds.length">策略　{{ r.policyIds.join('、') }}</small>
            </div>
            <div class="net-actions">
              <button class="net-icon" type="button" title="试算" aria-label="试算" @click="open('simulate',selected,r)"><CirclePlay :size="16"/></button>
              <button v-if="allowed" class="net-icon" type="button" title="编辑路由" aria-label="编辑路由" @click="open('routes',selected,r)"><Pencil :size="15"/></button>
            </div>
            <TrafficSplit v-if="r.canaryServiceId && r.canaryPercent" :primary="r.serviceId" :canary="r.canaryServiceId" :percent="r.canaryPercent"/>
            <SourceList v-if="r.aggregate" :value="r.aggregate"/>
          </div>
        </div>
        <div class="net-foot">
          <button class="btn" @click="close">关闭</button>
          <button v-if="allowed" class="btn primary" @click="open(page,selected)">编辑{{ meta.singular }}</button>
        </div>
      </div>
      <div v-else-if="panel==='remove' && selected" class="net-form">
        <div v-if="byDeployment">
          <b>{{ selected.name }}</b> 关联了 {{ selected.targets.length }} 个模型部署，请先在 AI 网关中解除关联。
          <p class="net-note">{{ selected.targets.map(t=>t.id).join('、') }}</p>
        </div>
        <div v-else-if="blocked">
          <b>{{ selected.name }}</b> 仍被 {{ selected.routes.length }} 条路由使用，请先解除关联。
          <p class="net-note">{{ selected.routes.map(r => r.id + (r.aggregate ? '（JSON 聚合）' : page === 'services' && r.canaryServiceId === selected?.id ? '（灰度服务）' : '')).join('、') }}</p>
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
          <button v-if="byDeployment" class="btn primary" @click="ctx.navigate('ai')">前往 AI 网关</button>
          <button v-else-if="blocked" class="btn primary" @click="open('details',selected)">查看关联</button>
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
.net-buttons { flex-wrap:wrap }
.net-panel {
  scroll-margin-top:80px;
  border:1px solid var(--net-stroke);
  border-radius:14px;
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
.net-tools { flex-wrap:wrap;gap:10px;padding:14px 18px;border-bottom:1px solid var(--subline) }
.net-scopes { display:flex;align-items:center;gap:4px;max-width:100%;overflow:auto;scrollbar-width:thin }
.net-scopes button { white-space:nowrap;height:34px;padding:0 10px;gap:7px;font-size:13px;font-weight:520;color:var(--net-muted);border-radius:8px }
.net-scopes button:not(:disabled):hover { background:var(--hover);color:var(--text) }
.net-scopes button:focus-visible { outline-offset:-2px }
.net-scopes span { font-size:11px;line-height:18px;min-width:18px;padding:0 5px;color:var(--net-muted);border-radius:6px;background:#eff3fa;font-weight:600 }
.net-scopes button[aria-pressed=true] { color:var(--net-accent);background:var(--net-tone);font-weight:610 }
.net-scopes button[aria-pressed=true] span { background:#fff;color:var(--net-accent);box-shadow:0 1px 3px #2150b21a }
.net-tools select { width:auto;min-width:105px }
.net-search { position:relative;flex:1;min-width:180px;max-width:292px;margin-left:auto }
.net-search svg { position:absolute;top:50%;transform:translateY(-50%);left:11px;color:var(--net-muted) }
.net-search input[type=search] { padding-left:34px;text-overflow:ellipsis }
.net-sort { font:inherit;gap:6px }
.net-sort svg { opacity:.58 }
.net-sort:hover,th:not([aria-sort=none]) .net-sort { color:var(--net-accent) }
.net-sort:hover svg,th:not([aria-sort=none]) .net-sort svg { opacity:1 }
.net-table .net-address { font:12.5px/1.5 ui-monospace,SFMono-Regular,Menlo,monospace }
.net-table .net-limit svg { vertical-align:-2px }
.net-ref .net-split { flex:1 0 100%;padding-top:4px }
.net-models { display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:10px }
.net-models button,.net-table .net-ai-link { display:inline-flex;color:var(--blue);font-size:13px;font-weight:560 }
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
.net-table small.net-query { white-space:normal;overflow-wrap:anywhere }
.net-table small:empty { display:none }
.net-link { color:var(--text);font-size:14px;font-weight:600;border:0;padding:0;background:none }
.net-id { display:flex;align-items:center;gap:11px }
.net-id > div { min-width:0 }
.net-id-symbol { display:grid;place-items:center;width:34px;height:34px;flex:none;border-radius:10px;background:linear-gradient(145deg,#f8faff,var(--net-tone));border:1px solid #dfe9fd;color:var(--net-accent) }
.kind-static { color:#23667f;border-color:#dbeef6;background:#eef8fc }
.kind-redirect { color:#856526;border-color:#f5ead4;background:#fff9ee }
.kind-ai { color:#604db6;border-color:#e7e1fb;background:#f6f3ff }
.kind-aggregate { color:#12776d;border-color:#cfeee8;background:#eaf8f3 }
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
.net-listener { display:inline-block;vertical-align:middle;max-width:calc(100% - 62px);overflow:hidden;white-space:nowrap;text-overflow:ellipsis;margin-left:6px;font-size:12px }
.net-table .net-secondary { font-size:12px;color:#485d80;margin-top:3px }
.net-full-note { white-space:pre-wrap;overflow-wrap:anywhere;max-height:120px;overflow-y:auto }
.net-ip-detail { display:grid;gap:5px;padding:12px 14px;border-radius:9px;background:var(--hover,#f6f9ff);font-size:13px }
.net-ip-detail div { max-height:140px;overflow:auto;color:var(--net-muted) }
.net-actions { gap:2px;justify-content:flex-end }
.net-pages { color:var(--net-muted);padding:11px 18px;font-size:12px;border-top:1px solid var(--subline);background:#fcfdff }
.net-pages button:not(.net-icon) { color:var(--net-accent);font-size:12px;gap:3px }
@media(max-width:1130px) {
  .net-table :is(th,td) { padding-inline:12px }
  .net-table th:last-child { width:150px }
  .net-id-symbol { display:none }
}
@media(max-width:760px) {
  .net-title { gap:12px }
  .net-tools { padding:12px;flex-wrap:wrap }
  .net-tools select { min-width:96px }
  .net-scopes { width:100%;flex-wrap:wrap }
  .net-scopes button { padding:0 7px }
  .net-scopes button:disabled { display:none }
  .net-table .net-ai-link { justify-self:start }
  .net-search { min-width:100px;max-width:none }
  .net-pages { padding:10px 12px }
  .net-table table,.net-table tbody { display:block;min-width:0 }
  .net-table thead { display:none }
  .net-table tbody tr {
    display:grid;
    grid-template-columns:minmax(0,1fr) minmax(92px,0.6fr);
    gap:12px;
    align-items:start;
    padding:15px;
  }
  .net-table tr td { min-width:0;padding:0;border:0 }
  .net-table td:nth-child(2) { text-align:right }
  .net-table .net-listener { display:block;max-width:100%;margin:4px 0 0 }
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
  .net-tools select { min-width:84px;padding-left:6px }
  .net-search input[type=search] { padding-right:5px }
  .net-table td:nth-child(1) .net-id-symbol { display:none }
}
</style>
