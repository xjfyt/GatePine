<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue'
import { ChevronDown, CircleAlert, Plug, RefreshCw, Search } from 'lucide-vue-next'
import type { Context } from '../../types'
import Dialog from './Dialog.vue'
import Pager from './Pager.vue'
import { authorizations, draftEntries, readPlugins, reports, selectPlugins, type Filter } from './PluginStatus'
import { dateTime, message, usePage } from './shared'

const props = defineProps<{ ctx:Context }>()
defineEmits<{ close:[] }>()
const snapshot = shallowRef<Awaited<ReturnType<typeof readPlugins>>>()
const loading = ref(false)
const error = ref('')
const draft = ref(false)
const query = ref('')
const filter = ref<Filter>('all')
const expanded = ref('')
const local = computed(() => draftEntries(props.ctx.config))
const entries = computed(() => draft.value ? local.value : snapshot.value?.entries ?? [])
const rows = computed(() => selectPlugins(entries.value, query.value, filter.value))
const { page, visible } = usePage(query, filter, draft)
watch(draft, () => { filter.value = 'all'; query.value = '' })
watch([draft, page, query, filter], () => { expanded.value = '' })

let closed = false
onBeforeUnmount(() => { closed = true })
onMounted(refresh)
async function refresh() {
  if (loading.value) return
  loading.value = true
  error.value = ''
  try {
    const result = await readPlugins(props.ctx, () => closed)
    if (!closed) snapshot.value = result
  } catch (err) {
    if (!closed) {
      snapshot.value = undefined
      error.value = message(err)
    }
  } finally {
    if (!closed) loading.value = false
  }
}
</script>

<template>
  <Dialog wide title="插件状态" :icon="Plug" subtitle="查看本实例的授权与报告，不主动连接插件。" @close="$emit('close')">
    <div class="summary">
      <div v-if="ctx.dirty" class="modes" role="group" aria-label="引用范围">
        <button type="button" :aria-pressed="!draft" @click="draft=false">已发布</button>
        <button type="button" :aria-pressed="draft" @click="draft=true">当前草案</button>
      </div>
      <div v-if="draft">
        <strong>草案基于 v{{ ctx.revision }} · {{ entries.length }} 个标识</strong>
        <span class="ops-tip">仅展示计划中的引用。发布后请核对生效版本和运行情况。</span>
      </div>
      <template v-else>
        <div role="status" :aria-busy="loading">
          <strong v-if="loading">正在读取插件状态…</strong>
          <strong v-else-if="error">无法读取插件状态</strong>
          <strong v-else-if="snapshot">已发布 v{{ snapshot.revision }} · {{ entries.length }} 个标识</strong>
          <span class="ops-tip" v-if="snapshot">{{ loading ? '上次读取' : '读取时间' }} {{ dateTime(snapshot.readAt) }}</span>
        </div>
        <button class="op-btn compact" type="button" aria-label="刷新插件状态" :disabled="loading" @click="refresh">
          <RefreshCw :size="13" :class="{'op-spin':loading}" />刷新
        </button>
      </template>
    </div>

    <template v-if="!draft">
      <p v-if="error" class="ops-failure" role="alert">{{ error }}</p>
      <p v-else-if="snapshot?.notice" class="notice" role="status"><CircleAlert :size="15" />{{ snapshot.notice }}</p>
      <p v-if="snapshot && snapshot.revision !== ctx.revision" class="ops-tip">
        策略列表仍基于 v{{ ctx.revision }}。本窗口未覆盖页面配置。
      </p>
    </template>

    <template v-if="entries.length">
      <div class="filters">
        <div class="op-search">
          <Search :size="15" />
          <input type="search" v-model="query" placeholder="搜索插件、策略或路由" aria-label="搜索插件、策略或路由">
        </div>
        <select v-if="!draft" v-model="filter" aria-label="插件状态筛选">
          <option value="all">全部状态</option>
          <option value="active">有占用</option>
          <option value="removed">已移除</option>
          <option value="unseen">未观察</option>
          <option value="issues">有不可用、繁忙或未确认记录</option>
        </select>
      </div>
      <div class="list" aria-label="插件列表">
        <p v-if="!rows.length" class="ops-empty">没有匹配的插件</p>
        <section v-for="{id, bindings, sample} in visible(rows)" :key="id" :aria-label="id">
          <button class="entry" type="button" :aria-expanded="expanded === id" :aria-label="'查看插件 ' + id"
            @click="expanded = expanded === id ? '' : id">
            <span class="identity">
              <strong>{{ id }}</strong>
              <span class="op-tag" v-if="!sample">草案</span>
              <span class="op-tag warn" v-else-if="!sample.configured">已移除</span>
              <span class="op-tag" v-else-if="!sample.sampled">已配置，未观察</span>
              <span class="op-tag live" v-else>已配置</span>
            </span>
            <span v-if="bindings" class="references">{{ bindings.length }} 项策略 · {{ bindings.reduce((n, b) => n + b.routes.length, 0) }} 条路由</span>
            <span v-else-if="sample?.configured" class="references">引用待核对</span>
            <span class="metrics" v-if="sample?.sampled">
              <span>授权中 <b :class="{used:sample.inFlight}">{{ sample.inFlight }}</b></span>
              <span>报告占用 <b :class="{used:sample.reportPending}">{{ sample.reportPending }}</b></span>
              <span v-if="sample.reportFailed" class="failed">报告未确认 <b>{{ sample.reportFailed }}</b></span>
              <span v-if="sample.unavailable || sample.busy" class="failed">曾不可用或繁忙</span>
            </span>
            <ChevronDown :size="16" />
          </button>
          <div v-if="expanded === id" class="detail">
            <p v-if="sample && !sample.configured" class="notice">已发布策略不再引用。请核对旧请求和报告，保留回退所需的插件。</p>
            <p v-if="sample && !sample.sampled" class="ops-tip">当前没有样本。重启或记录淘汰也会清空计数，请在隔离入口验证。</p>
            <template v-if="sample?.sampled">
              <div class="outcome">
                <span>最近授权 <b>{{ sample.lastAuthorization ? authorizations[sample.lastAuthorization] : '暂无结果' }}</b></span>
                <span>{{ dateTime(sample.lastAuthorizationAt ?? undefined) }}</span>
              </div>
              <dl>
                <div><dt>放行</dt><dd>{{ sample.allowed }}</dd></div>
                <div><dt>拒绝</dt><dd>{{ sample.denied }}</dd></div>
                <div><dt>不可用</dt><dd :class="{failed:sample.unavailable}">{{ sample.unavailable }}</dd></div>
                <div><dt>繁忙</dt><dd :class="{failed:sample.busy}">{{ sample.busy }}</dd></div>
              </dl>
              <div class="outcome">
                <span>最近报告 <b>{{ sample.lastReport ? reports[sample.lastReport] : '暂无结果' }}</b></span>
                <span>{{ dateTime(sample.lastReportAt ?? undefined) }}</span>
              </div>
              <dl>
                <div><dt>已确认</dt><dd>{{ sample.reportAcknowledged }}</dd></div>
                <div><dt>重试</dt><dd>{{ sample.reportRetries }}</dd></div>
                <div><dt>未确认</dt><dd :class="{failed:sample.reportFailed}">{{ sample.reportFailed }}</dd></div>
              </dl>
              <p v-if="sample.reportFailed" class="notice">有报告最终未获确认，请核对插件侧持久记录，避免重复扣费。</p>
              <p class="ops-tip">累计结果合并同标识的策略和版本。最近结果只反映调用当时的情况。</p>
            </template>
            <div v-if="bindings" class="bindings">
              <strong>{{ draft ? '草案' : '已发布' }}策略与路由</strong>
              <p v-for="item in bindings" :key="item.policy">
                <b>{{ item.policy }}</b> · {{ item.routes.join('、') || '未绑定路由' }}
              </p>
            </div>
          </div>
        </section>
        <Pager v-model="page" :count="rows.length" />
      </div>
      <div class="ops-tip" v-if="!draft && snapshot">
        保留样本 {{ snapshot.sampled }} / {{ snapshot.capacity }} · 已淘汰 {{ snapshot.evictions }} 次。重启或空闲记录淘汰后重新计数。
        授权与报告占用可能重叠。长流、排队和重试都可能占用报告名额。
        <strong>撤下最后一条策略引用后停止新授权。占用归零后仍需核对失败报告和账本。</strong>
      </div>
    </template>
    <div v-else-if="draft || snapshot" class="ops-empty">
      <Plug :size="22" />
      <strong v-if="draft">草案未引用插件</strong>
      <strong v-else-if="!snapshot?.enabled">实例未启用插件</strong>
      <strong v-else>已启用，暂无引用或样本</strong>
      <span>此处只显示策略引用和保留的运行记录，不扫描安装目录。</span>
    </div>
    <details class="guide" :open="!entries.length && !loading && !error">
      <summary>安装、切换与回退<ChevronDown :size="15" /></summary>
      <ol>
        <li>在主机准备权限为 0700 的专用目录。设置 GATEPINE_PLUGIN_DIR 为绝对路径并重启网关。用相同的非特权用户启动受信插件，监听目录内的 &lt;标识&gt;.sock。</li>
        <li>在策略中绑定新标识，先用隔离入口验证授权和报告，再切换正式路由并发布。新旧版本各用独立标识。</li>
        <li>逐实例核实旧流已结束、重试已完成、报告已对账。回退前确认旧程序和账本可用，再恢复原绑定并发布。</li>
      </ol>
    </details>
  </Dialog>
</template>

<style scoped>
.summary,.modes,.filters,.identity,.metrics,.outcome,.notice,.guide summary { display:flex;align-items:center;flex-wrap:wrap;gap:8px }
.summary { background:linear-gradient(112deg,#edf4ff,#fafcff);padding:12px 14px;border-radius:12px;border:1px solid #d8e6ff;gap:10px 14px;color:var(--navy) }
.summary strong { font-size:13px }
.summary .op-btn { margin-left:auto;color:var(--blue) }
.modes { background:#e0eafb;border-radius:9px;padding:3px;gap:2px }
.modes button { font-size:12px;padding:6px 11px;border-radius:7px }
.modes [aria-pressed=true] { background:var(--panel);color:var(--blue);box-shadow:var(--shadow);font-weight:600 }
.notice { background:#fff5e7;color:#904b14;font-size:12px;line-height:1.65;border-radius:8px;padding:9px 11px }
.filters { font-size:13px;gap:10px }
.filters .op-search { max-width:none;min-width:0 }
.filters input[type=search] { padding-right:10px }
.filters input[type=search]::-webkit-search-cancel-button { display:block }
.filters select { width:auto;max-width:100% }
.list { color:var(--muted);border:1px solid var(--line);border-radius:12px;font-size:12px;font-variant-numeric:tabular-nums;container:ops / inline-size }
section + section { border-top:1px solid var(--subline) }
.entry { display:grid;align-items:center;grid-template-columns:minmax(0,1fr) auto 16px;text-align:left;width:100%;gap:6px 14px;padding:13px 15px;color:inherit;border-radius:10px }
.entry:hover,.entry[aria-expanded=true] { background:var(--hover) }
.entry[aria-expanded=true] svg,.guide[open] svg { transform:rotate(180deg) }
.identity strong { color:var(--text);font-size:14px;overflow-wrap:anywhere }
.live { color:var(--blue);background:var(--soft) }
.entry svg { grid-area:1 / 3 }
.metrics { grid-column:1 / 4;gap:5px 16px }
.metrics b { margin-left:3px;font-size:14px }
.used { color:var(--blue) }
.failed { color:var(--danger) }
.detail { padding:8px 15px 15px;display:grid;grid-template-columns:minmax(0,1fr);gap:10px }
.outcome { justify-content:space-between }
.outcome b,.bindings strong,.ops-tip strong { color:var(--navy) }
dl { margin:0;padding:10px 12px;background:var(--bg);display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:10px;border-radius:8px }
dd { margin:3px 0 0;color:var(--text);font-weight:600;font-size:14px }
.bindings { max-height:180px;overflow:auto;line-height:1.75 }
.bindings p { padding-top:4px }
.guide { font-size:13px;color:var(--navy) }
.guide summary { cursor:pointer;justify-content:space-between }
.guide summary::-webkit-details-marker { display:none }
.guide summary:focus-visible { outline:2px solid var(--blue);outline-offset:4px }
.guide ol { font-size:12px;line-height:1.75;color:var(--muted);padding-left:19px;margin-bottom:0 }
.guide li+li { margin-top:6px }
@container ops (max-width:460px) {
  .entry { grid-template-columns:minmax(0,1fr) 16px;padding:12px }
  .entry svg { grid-column:2 }
  .references,.metrics { grid-column:1 / 3 }
  dl { grid-template-columns:repeat(2,minmax(0,1fr)) }
}
@media (max-width:580px) {
  .filters select { width:100% }
  .summary { padding:11px }
  .summary .op-btn { margin-left:0 }
}
</style>
