<script setup lang="ts">
import { computed, ref } from 'vue'
import { Check, Minus, ShieldCheck, SlidersHorizontal, Eye, ArrowUpRight, Info } from 'lucide-vue-next'
import type { Role } from '../../types'
import { roles } from './shared'
import type { Account } from './identity'

const props = defineProps<{ accounts: Account[] }>()
defineEmits<{ members: [role: Role] }>()
const emblems = { admin: ShieldCheck, operator: SlidersHorizontal, viewer: Eye }
const levels:Role[] = ['admin','operator','viewer']
const matrix: { name:string; tip:string; allowed:Role[] }[] = [
  { name:'监控与审计', tip:'指标、请求日志与管理操作记录', allowed:levels },
  { name:'读取网关配置', tip:'配置导出、证书状态与历史版本', allowed:levels },
  { name:'发布配置', tip:'站点、服务、监听、路由、策略与 AI 目标', allowed:['admin','operator'] },
  { name:'回滚版本', tip:'将历史配置发布为新版本', allowed:['admin','operator'] },
  { name:'导入证书', tip:'上传证书链与私钥', allowed:['admin'] },
  { name:'管理成员与 SSO', tip:'调整角色、绑定身份、启用、停用与删除账号', allowed:['admin'] },
  { name:'管理访问密钥', tip:'查看清单、签发、轮换与撤销', allowed:['admin'] },
]
const differences=ref(false)
const visible=computed(()=>differences.value ? matrix.filter(row=>row.allowed.length!==levels.length) : matrix)
const focused=ref<Role>()
</script>
<template>
  <section aria-label="内置角色权限矩阵">
    <div class="role-intro">
      <div><h3>角色权限矩阵</h3><p class="ops-tip">点击角色人数可查看对应成员。权限按网关实例分配。</p></div>
      <button type="button" class="toggle" :aria-pressed="differences" @click="differences=!differences">
        <span/>只看差异
      </button>
    </div>
    <div class="ops-scroll">
      <table>
        <thead><tr>
          <th>管理能力 <span class="op-tag">{{ visible.length }} 项</span></th>
          <th v-for="level in levels" :key="level" :class="{highlight:level===focused}">
            <button class="role-link" @click="$emit('members',level)" :aria-label="'查看'+roles[level]+'成员'"
              @mouseenter="focused=level" @mouseleave="focused=undefined" @focus="focused=level" @blur="focused=undefined">
              <component :is="emblems[level]" :size="16"/>{{ roles[level] }}
              <span>{{ props.accounts.filter(u => u.role===level).length }} 人</span><ArrowUpRight :size="12"/>
            </button>
          </th>
        </tr></thead>
        <tbody>
          <tr v-for="entry in visible" :key="entry.name">
            <td><strong>{{ entry.name }}</strong><p class="ops-tip">{{ entry.tip }}</p></td>
            <td v-for="level in levels" :key="level" :class="{highlight:level===focused}">
              <span v-if="entry.allowed.includes(level)" class="grant" aria-label="允许" title="允许"><Check :size="15" :stroke-width="2.4" /></span>
              <span v-else class="deny" aria-label="无权限" title="无权限"><Minus :size="15"/></span>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
    <p class="ops-tip role-footer"><Info :size="14"/>管理成员、绑定 SSO 和管理访问密钥需使用管理员登录会话。即使选择管理员角色，访问密钥也无法执行这些操作。</p>
  </section>
</template>
<style scoped>
.role-intro {display:flex;align-items:center;justify-content:space-between;gap:12px;padding:21px 20px}
.role-intro h3 {margin-bottom:4px}
.role-footer {display:flex;align-items:flex-start;gap:7px;padding:15px 20px;border-top:1px solid var(--subline)}
.role-footer svg {margin-top:3px}
.toggle {flex:none;font-size:12px;color:var(--muted);gap:8px;padding:7px 0}
.toggle span {display:flex;align-items:center;width:30px;height:18px;padding:2px;background:#c3cede;border-radius:12px;transition:background .16s}
.toggle span::before {content:'';width:14px;height:14px;background:white;border-radius:50%;box-shadow:0 1px 3px #12325b33;transition:transform .16s}
.toggle[aria-pressed=true] span {background:var(--blue)}
.toggle[aria-pressed=true] span::before {transform:translateX(12px)}
.ops-scroll .op-tag {margin-left:6px;font-size:11px}
.ops-scroll .highlight {background:var(--hover)}
.ops-scroll td {padding-block:12px}
.ops-scroll :is(td,th):not(:first-child) {text-align:center;width:20%;min-width:132px}
.ops-scroll td:first-child {min-width:230px;white-space:normal}
.role-link {color:var(--navy);font-size:13px}
button:hover {color:var(--blue)}
.role-link span {color:var(--muted);font-weight:400;font-size:12px}
.grant,.deny {display:inline-flex;align-items:center;justify-content:center;width:25px;height:25px;vertical-align:middle;color:#98a6bf}
.grant {background:var(--soft);color:var(--blue);border-radius:50%}
@container ops (max-width:760px) {
  .role-intro {padding:14px}
  .ops-scroll .op-tag {display:none}
  .ops-scroll table {table-layout:fixed;width:100%}
  .ops-scroll :is(td,th):not(:first-child) {min-width:0;width:21%;padding:9px 1px}
  .ops-scroll :is(td,th):first-child {min-width:0;padding:10px 8px 10px 12px;font-size:12px;white-space:normal}
  .role-link {display:inline-grid;gap:1px;font-size:12px;white-space:normal}
  .role-link span {color:var(--blue)}
  .role-link svg {display:none}
  td .ops-tip {display:none}
  .role-footer {padding:12px}
}
</style>
