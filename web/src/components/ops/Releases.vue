<script setup lang="ts">
import { computed, ref, shallowRef } from 'vue'
import { History, RotateCcw, ArrowRight, FileClock, Info, GitCommitHorizontal, UserRound } from 'lucide-vue-next'
import Pager from './Pager.vue'
import type { Config, Context } from '../../types'
import Dialog from './Dialog.vue'
import Search from './Search.vue'
import ReleaseSummary from './ReleaseSummary.vue'
import { usePage, dateTime, matches, message, useList } from './shared'

type Revision = { revision: number; reason: string; actor: string; createdAt: string }
type Preview = { changes: string[]; warnings: string[] }
const { ctx } = defineProps<{ ctx: Context }>()
const { list, loading, failed, refresh } = useList<Revision>(ctx, '/revisions')
const query = ref('')
const filtered = computed(() => list.value.filter(r => matches(query.value, r.actor, r.reason, 'v'+r.revision)))
const target = ref<Revision>()
const snapshot = shallowRef<Config>()
const preview = shallowRef<Preview>()
const reason = ref('')
const busy = ref(false)
const error = ref('')
const base = ref(0)
const confirming = ref(false)
const blocked = computed(() => {
  if (ctx.role === 'viewer') return '当前账号仅可查看历史版本。'
  if (ctx.dirty) return '有未发布的改动，请先发布或放弃草案。'
  if (ctx.revision !== base.value) return '生效版本已发生变化，请重新预览。'
  return ''
})
let sequence = 0
function close() {
  sequence++
  target.value = undefined
  snapshot.value = preview.value = undefined
  busy.value = confirming.value = false
  error.value = reason.value = ''
}
async function inspect(row: Revision, rollback = false) {
  close()
  const ticket = sequence
  base.value = ctx.revision
  target.value = row
  reason.value = '恢复至版本 v'+row.revision
  busy.value = true
  try {
    const response = await ctx.api<{config: Config}>('/revisions/'+row.revision)
    if (ticket !== sequence) return
    snapshot.value = response.config
    if (!rollback || blocked.value) return
    const impact = await ctx.api<Preview>('/preview','POST',{
      baseRevision: base.value, config: response.config, reason: reason.value,
    })
    if (ticket !== sequence) return
    preview.value = impact
    confirming.value = true
  } catch (err) {
    if (ticket === sequence) error.value = message(err)
  } finally {
    if (ticket === sequence) busy.value = false
  }
}
async function restore() {
  if (!target.value || blocked.value || busy.value || !confirming.value) return
  if (!reason.value.trim()) { error.value = '请填写回滚原因。'; return }
  busy.value = true
  error.value = ''
  let published = false
  try {
    const result = await ctx.api<{revision:number}>('/rollback','POST',{
      baseRevision:base.value, revision:target.value.revision, reason:reason.value.trim(),
    })
    published = true
    confirming.value = false
    await ctx.reload()
    ctx.toast('已恢复配置，当前生效版本 v'+result.revision,'success')
    close()
  } catch (err) {
    error.value = published ? '回滚已提交，但读取新配置失败。请刷新页面核对生效版本。' : message(err)
  } finally {
    busy.value = false
  }
}
const { page, visible } = usePage(query)
</script>
<template>
  <div class="ops-card">
    <Search v-model="query" placeholder="搜索版本、说明或发布人" :loading="loading" @refresh="refresh">
      <span v-if="ctx.revision" class="op-tag good">当前 v{{ ctx.revision }}</span>
    </Search>
    <p class="ops-failure" v-if="failed" role="alert">{{ failed }}</p>
    <div class="ops-line" v-else-if="ctx.dirty"><Info :size="14"/>有未发布的改动，请先发布或放弃草案再回滚。</div>
    <div v-if="filtered.length" class="ops-scroll op-mobile-list">
      <table>
        <thead><tr><th>版本</th><th>发布说明</th><th>发布人</th><th>发布时间</th><th>操作</th></tr></thead>
        <tbody>
          <tr v-for="row in visible(filtered)" :key="row.revision">
            <td><div class="version" :class="{current:row.revision===ctx.revision}">
              <GitCommitHorizontal :size="21"/><strong class="op-mono">v{{ row.revision }}</strong>
              <span v-if="row.revision===ctx.revision" class="op-tag good">生效中</span>
            </div></td>
            <td class="op-wrap">{{ row.reason || '未填写说明' }}</td>
            <td><span class="actor"><UserRound :size="14"/>{{ row.actor }}</span></td>
            <td class="op-mono">{{ dateTime(row.createdAt) }}</td>
            <td><div class="op-actions">
              <button class="op-btn compact" @click="inspect(row)"><FileClock :size="13"/>查看</button>
              <button v-if="row.revision!==ctx.revision && ctx.role!=='viewer'" class="op-btn compact" :disabled="ctx.dirty" @click="inspect(row,true)"><RotateCcw :size="13"/>回滚</button>
            </div></td>
          </tr>
        </tbody>
      </table>
    </div>
    <div v-else-if="!failed" class="ops-empty">
      <History/><strong>{{ query ? '没有匹配的版本' : loading ? '正在加载版本' : '尚无发布记录' }}</strong>
      <button v-if="query" class="op-btn" @click="query=''">清空搜索</button>
      <span v-else>配置发布成功后，可以在这里查阅和恢复历史版本。</span>
    </div>
    <Pager v-model="page" :count="filtered.length" />
  </div>
  <p class="ops-tip">网关保留最近 100 个发布版本。回滚会产生新版本，账号、挂载目录和证书文件不会随配置恢复。</p>
  <Dialog v-if="target" :icon="FileClock" :title="confirming ? '确认回滚配置' : '配置版本 v'+target.revision" :busy="busy" :error="error"
    :submit="confirming && !blocked ? '确认回滚并发布' : undefined" :danger="confirming" @close="close" @submit="restore">
    <div v-if="confirming" class="op-actions">
      <span class="op-tag">生效 v{{ base }}</span><ArrowRight :size="14"/><span class="op-tag good">恢复 v{{ target.revision }} 的配置</span>
    </div>
    <div>
      <strong class="op-wrap">{{ target.reason || '未填写说明' }}</strong>
      <p class="ops-tip">{{ target.actor }} · {{ dateTime(target.createdAt) }}</p>
    </div>
    <span v-if="busy" class="ops-tip" role="status">正在处理…</span>
    <ReleaseSummary v-if="snapshot && !confirming" :snapshot="snapshot" :base="ctx.config"
      :dirty="ctx.dirty" :version="target.revision" :current="ctx.revision"/>
    <template v-if="preview">
      <p v-if="blocked" class="ops-failure">{{ blocked }}</p>
      <div v-if="preview.changes.length" class="ops-stack">
        <strong>将应用的变更</strong>
        <p v-for="(item,index) in preview.changes" :key="index" class="op-wrap">{{ item }}</p>
      </div>
      <p v-for="(warning,index) in preview.warnings" :key="index" class="ops-failure">{{ warning }}</p>
      <label>回滚原因<input v-model="reason" required maxlength="300" :disabled="busy"/></label>
      <p class="ops-tip">确认后，历史配置将作为新版本立即发布。请先确认依赖的证书、挂载目录和端口仍然可用。</p>
    </template>
  </Dialog>
</template>
<style scoped>
.version,.actor {display:flex;align-items:center;gap:7px;color:var(--muted)}
.actor {overflow-wrap:anywhere;white-space:normal;max-width:220px}
.version.current {color:var(--blue)}
.version .op-mono {font-size:14px}
td:last-child {width:1%}
td:last-child .op-actions {justify-content:flex-end}
.ops-scroll th:last-child {text-align:right}
@container ops (max-width:760px) {
  .ops-scroll td:first-child {grid-column:1;grid-row:1}
  .ops-scroll td:nth-child(2) {grid-column:1/3;grid-row:2;font-weight:520}
  .ops-scroll td:nth-child(3) {grid-column:1/3;grid-row:3;color:var(--muted)}
  .ops-scroll td:nth-child(4) {grid-column:1/3;grid-row:4;color:var(--muted)}
  .ops-scroll td:last-child {grid-column:2;grid-row:1;width:auto}
}
@container ops (max-width:340px) {
  .ops-scroll td:last-child {grid-column:1/3;grid-row:5}
}
</style>
