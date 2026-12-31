<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, shallowRef } from 'vue'
import { ArrowDown, ArrowLeft, ArrowUp, Layers3, Search, X } from 'lucide-vue-next'
import type { Context } from '../../types'
import Dialog from './Dialog.vue'
import Pager from './Pager.vue'
import { usePage, matches, message } from './shared'
import { aggregatePolicyIssue, authConflict, pluginConflict, corsConflict, policyOrigins } from './PolicyRules'
import { bindingLimit, reviewBindings, routeOptions, togglePage, type Mode } from './BindingPlan'

const props = defineProps<{ctx:Context}>()
const emit = defineEmits<{close:[]}>()
const mode = ref<Mode>('append')
const steps = ['选择策略','选择路由','预览变更']
const step = ref(0)
const heading = ref<HTMLElement>()
const busy = ref(false)
const error = ref('')
const policySearch = ref('')
const routeSearch = ref('')
const chosen = ref<string[]>([])
const targets = shallowRef(new Set<string>())
const only = ref(false)
const filter = ref('')
const review = shallowRef<ReturnType<typeof reviewBindings>>()
const policies = computed(()=>props.ctx.config.policies.filter(p=>matches(policySearch.value,p.id,p.note ?? '')))
const options = computed(()=>routeOptions(props.ctx.config))
const routes = computed(()=>options.value.filter(({route,terms})=>
  (!only.value || targets.value.has(route.id)) && matches(routeSearch.value,...terms)))
const results = computed(()=>review.value?.rows.filter(row=>!filter.value || row.status===filter.value) ?? [])
const {page:policyPage,visible:policyRows} = usePage(policySearch)
const {page:routePage,visible:routeRows} = usePage(routeSearch,only)
const {page:resultPage,visible:resultRows} = usePage(filter)
const current = computed(()=>routeRows(routes.value))
const action = computed(()=>{
  if (step.value===0) return chosen.value.length ? '选择路由' : undefined
  if (step.value===1) return targets.value.size ? '预览变更' : undefined
  return review.value?.changed && !review.value.blocked ? '校验并保存到草案' : undefined
})
let mounted = true
onBeforeUnmount(()=>{ mounted=false })

function move(i:number,by:number) {
  const list = chosen.value
  if (i+by<0 || i+by>=list.length) return
  list.splice(i+by,0,...list.splice(i,1))
}
function go(index:number) {
  if (busy.value) return
  step.value = index
  error.value = ''
  if (index!==2) review.value = undefined
  nextTick(()=>{
    heading.value?.focus({preventScroll:true})
    heading.value?.closest('.op-fields')?.scrollTo(0,0)
  })
}
function selectPage(checked:boolean) {
  targets.value = togglePage(targets.value,current.value,checked)
}
async function submit() {
  if (!action.value || busy.value) return
  if (step.value===0) return go(1)
  try {
    if (step.value===1) {
      review.value = reviewBindings(props.ctx,chosen.value,targets.value,mode.value,
        {aggregatePolicyIssue,authConflict,pluginConflict,corsConflict,policyOrigins})
      filter.value = review.value.blocked ? 'blocked' : ''
      resultPage.value = 1
      go(2)
      return
    }
    const report = review.value
    if (!report) return
    busy.value = true
    error.value = ''
    const warnings = await report.save(()=>mounted)
    props.ctx.toast(`已更新 ${report.changed} 条路由草案。`+
      (warnings ? `请在预览发布时核对 ${warnings} 条提醒。` : '发布后生效。'),'success')
    emit('close')
  } catch (e) {
    if (mounted) error.value = message(e)
  } finally { busy.value = false }
}
</script>

<template>
  <Dialog wide title="批量绑定与解绑" :icon="Layers3" :submit="action" :busy="busy" :error="error"
    :subtitle="'基于草案 v'+ctx.revision+'，校验通过后仅保存到草案。'" @submit="submit" @close="emit('close')">
    <div ref="heading" class="steps" role="group" tabindex="-1" :aria-label="'步骤 '+(step+1)+'，'+steps[step]">
      <span v-for="(name,i) in steps" :key="name" :aria-current="i===step?'step':undefined"><b>{{ i+1 }}</b>{{ name }}</span>
    </div>
    <template v-if="step===0">
      <div class="modes">
        <button type="button" :aria-pressed="mode==='append'" @click="mode='append'">追加绑定</button>
        <button type="button" :aria-pressed="mode==='remove'" @click="mode='remove'">解除绑定</button>
      </div>
      <div>
        <div class="tools"><strong>已选 {{ chosen.length }} / {{ bindingLimit }} 项</strong>
          <button v-if="chosen.length" type="button" class="link" @click="chosen=[]">清空已选策略</button>
        </div>
        <p class="ops-tip">{{ mode==='append' ? '新增策略按勾选顺序追加。已经绑定的项保留原位置。' : '仅解除所选路由上的引用，保留共享策略和其他路由。' }}</p>
        <div v-if="chosen.length" class="order">
          <div v-for="(id,i) in chosen" :key="id">
            <strong>{{ i+1 }} · {{ id }}</strong>
            <template v-if="mode==='append' && chosen.length>1">
              <button type="button" :aria-label="'上移 '+id" :disabled="!i" @click="move(i,-1)"><ArrowUp :size="14"/></button>
              <button type="button" :aria-label="'下移 '+id" :disabled="i===chosen.length-1" @click="move(i,1)"><ArrowDown :size="14"/></button>
            </template>
            <button type="button" :aria-label="'取消选择 '+id" @click="chosen.splice(i,1)"><X :size="14"/></button>
          </div>
        </div>
      </div>
      <div class="search"><Search :size="15"/><input type="search" aria-label="批量搜索策略" placeholder="搜索策略标识、备注"
        v-model="policySearch" @keydown.enter.prevent></div>
      <div class="list">
        <label v-for="p in policyRows(policies)" :key="p.id" class="op-check">
          <input type="checkbox" v-model="chosen" :value="p.id" :aria-label="'选择策略 '+p.id"
            :disabled="chosen.length>=bindingLimit && !chosen.includes(p.id)">
          <span><strong>{{ p.id }}</strong><small v-if="p.note">{{ p.note }}</small></span>
        </label>
        <p v-if="!policies.length" class="ops-tip">没有匹配的策略。请更换关键词。</p>
      </div>
      <Pager v-model="policyPage" :count="policies.length"/>
    </template>
    <template v-else-if="step===1">
      <div class="tools">
        <button type="button" class="link" @click="go(0)"><ArrowLeft :size="14"/>返回选策略</button>
        <strong>{{ mode==='append' ? '追加' : '解除' }} {{ chosen.length }} 项 · 已选 {{ targets.size }} 条路由</strong>
      </div>
      <div class="search"><Search :size="15"/><input type="search" aria-label="批量搜索路由" placeholder="查域名、服务、路由或备注"
        v-model="routeSearch" @keydown.enter.prevent></div>
      <div class="tools">
        <label class="op-check"><input type="checkbox" v-model="only">只看已选</label>
        <button type="button" class="link" :disabled="!current.length" @click="selectPage(true)">选中本页</button>
        <button type="button" class="link" :disabled="!current.length" @click="selectPage(false)">取消本页</button>
        <button type="button" class="link" :disabled="!targets.size" @click="targets=new Set()">清空选择</button>
      </div>
      <div class="list">
        <label v-for="{route:r} in current" :key="r.id" class="op-check">
          <input type="checkbox" :checked="targets.has(r.id)" :aria-label="'选择路由 '+r.id"
            @change="targets=togglePage(targets,[{route:r}],!targets.has(r.id))">
          <span><strong>{{ r.id }} <em v-if="r.note">{{ r.note }}</em></strong>
            <small>{{ r.listenerId }} · {{ r.host || '*' }}{{ r.pathPrefix }} · {{ r.aggregate ? 'JSON 聚合' : r.serviceId || r.action }}</small>
            <small v-if="r.policyIds.length">已绑定 {{ r.policyIds.join(' → ') }}</small>
          </span>
        </label>
        <p v-if="!current.length" class="ops-tip">{{ options.length ? '没有匹配的路由，请检查筛选条件。' : '尚无可绑定策略的 HTTP 或 HTTPS 路由。' }}</p>
      </div>
      <Pager v-model="routePage" :count="routes.length"/>
      <p class="ops-tip">仅显示 HTTP 和 HTTPS 路由。筛选和翻页会保留之前的选择。</p>
    </template>
    <template v-else-if="review">
      <div class="tools">
        <button type="button" class="link" :disabled="busy" @click="go(1)"><ArrowLeft :size="14"/>返回选择</button>
        <strong>{{ mode==='append' ? '拟追加' : '拟解除' }} {{ review.edits }} 项引用 · 跳过 {{ review.skipped }} 项</strong>
      </div>
      <div class="impact">
        <strong>共享影响 · {{ review.rows.length }} 条目标路由</strong>
        <div v-for="p in review.counts" :key="p.id">
          <span>{{ p.id }}</span><b>{{ p.before }} → {{ p.after }}</b><small>未选中 {{ p.outside }} 条</small>
        </div>
        <p class="ops-tip">{{ mode==='append' ? '原路由与新增路由共享策略额度。头改写按顺序执行，后者可以覆盖前者。' :
          '只解除所选引用。移除认证、IP 或限流规则可能放宽访问限制，请确认范围。' }}</p>
      </div>
      <p v-if="review.blocked" class="stop" role="alert">{{ review.blocked }} 条路由存在冲突，整批未保存。请返回调整选择。</p>
      <p v-else-if="!review.changed" class="ops-tip" role="status">所选路由均无需变更，草案保持原样。</p>
      <div class="modes">
        <button v-for="s in [{id:'',text:'全部'},{id:'changed',text:'变更'},{id:'blocked',text:'冲突'},{id:'skipped',text:'跳过'}]"
          :key="s.id" :aria-pressed="filter===s.id" type="button" @click="filter=s.id">
          {{ s.text }} {{ s.id==='changed' ? review.changed : s.id==='blocked' ? review.blocked : s.id ? review.rows.length-review.changed-review.blocked : review.rows.length }}
        </button>
      </div>
      <div class="list">
        <article v-for="row in resultRows(results)" :key="row.route.id">
          <strong>{{ row.route.id }} <em v-if="row.route.note">{{ row.route.note }}</em></strong>
          <small>{{ row.route.listenerId }} · {{ row.route.host || '*' }}{{ row.route.pathPrefix }}</small>
          <small>原顺序 · {{ row.before.join(' → ') || '无' }}</small>
          <strong class="next">最终顺序 · {{ row.after.join(' → ') || '无' }}</strong>
          <small v-if="row.skip.length">跳过 · {{ row.skip.join('、') }}</small>
          <small v-if="row.conflict" class="stop">{{ row.conflict }}</small>
        </article>
        <p v-if="!results.length" class="ops-tip">这一分类下没有路由。</p>
      </div>
      <Pager v-model="resultPage" :count="results.length"/>
    </template>
  </Dialog>
</template>

<style scoped>
.steps,.modes,.tools,.order,.order>div,.impact>div{display:flex;align-items:center;flex-wrap:wrap;gap:8px}
.steps{justify-content:space-between;font-size:12px;color:var(--muted);outline:none}
.steps span{display:flex;align-items:center;gap:5px;font-weight:550}
.steps b{display:grid;place-items:center;border-radius:50%;width:20px;height:20px;background:var(--bg)}
.steps [aria-current],.next,.link{color:var(--blue)}
.steps [aria-current] b{color:white;background:var(--blue)}
.modes{display:grid;grid-auto-flow:column;grid-auto-columns:minmax(0,1fr);padding:4px;border:1px solid var(--subline);border-radius:10px;gap:2px;background:var(--bg)}
.modes button{min-width:0;padding:8px 2px;color:var(--muted);border-radius:7px;font-size:13px;white-space:normal}
.modes button[aria-pressed=true]{background:white;color:var(--blue);font-weight:600;box-shadow:var(--shadow)}
.tools{font-size:13px;gap:6px 12px}
.tools>*:first-child{margin-right:auto}
.link{gap:4px;padding:4px 0}
.link:hover:enabled{text-decoration:underline}
button:disabled{opacity:.5;cursor:default}
.order{margin-top:8px;max-height:142px;overflow-y:auto}
.order>div{font-size:12px;background:var(--soft);border:1px solid #d8e6ff;color:var(--navy);padding:2px 5px 2px 9px;gap:1px;border-radius:8px;max-width:100%;flex-wrap:nowrap}
.order strong{min-width:0;margin-right:6px}
.order button{flex:none;width:25px;height:28px;border-radius:5px;color:var(--blue)}
.order button:enabled:hover{background:white}
.search{position:relative}
.search svg{position:absolute;top:50%;left:11px;transform:translateY(-50%);color:var(--muted);pointer-events:none}
.search input{padding-left:34px;width:100%;font-size:13px}
.list{display:grid;grid-template-columns:minmax(0,1fr);gap:7px;max-height:min(38dvh,365px);overflow:auto;scrollbar-gutter:stable;scroll-padding:5px}
.list label,.list article{border:1px solid var(--line);padding:10px 12px;border-radius:10px;line-height:1.5;font-size:13px}
.list label:has(:enabled):hover{border-color:#b8cdf5}
.list label:has(:checked){background:var(--soft);border-color:#b8cdf5}
.list label:has(:disabled){opacity:.65;cursor:default}
.list input{flex:none}
.list span{min-width:0}
.list em,.list small,.impact small{font-weight:400;color:var(--muted);font-style:normal;font-size:12px}
.list em{margin-left:4px}
.list small,.next{display:block}
.stop,.list .stop{font-weight:550;color:var(--danger);font-size:13px}
.impact{background:var(--hover);border:1px solid var(--line);border-radius:11px;padding:12px 14px;font-size:13px;display:grid;grid-template-columns:minmax(0,1fr);gap:5px}
.impact span{flex:1 1 90px}
.impact b{color:var(--blue);font-variant-numeric:tabular-nums}
@media(max-width:440px) {
  .steps{gap:4px;font-size:11px}
  .steps span{gap:3px}
  .steps b{width:17px;height:17px}
  .modes button{font-size:12px}
  .tools{gap:4px 8px;font-size:12px}
  .impact{padding:10px}
}
</style>
