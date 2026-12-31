<script setup lang="ts">
import { Fingerprint, ShieldCheck } from 'lucide-vue-next'
import Dialog from './Dialog.vue'

defineEmits<{ close:[] }>()
const variables = [
  ['ISSUER','身份提供方公布的发行地址'],
  ['CLIENT_ID','已注册的客户端标识'],
  ['CLIENT_SECRET','由部署系统注入的客户端密钥'],
  ['REDIRECT_URI','已登记的完整回调地址'],
]
</script>
<template>
  <Dialog title="配置单点登录" :icon="Fingerprint" @close="$emit('close')">
    <ol>
      <li>
        <h3>在身份平台登记应用</h3>
        <p>添加 OIDC 机密客户端，启用授权码、PKCE S256 和 openid。将管理端的 HTTPS 域名与以下路径拼成回调地址。</p>
        <code class="path">/admin/v1/oidc/callback</code>
      </li>
      <li>
        <h3>在网关主机设置环境变量</h3>
        <p>同时设置以下四项，然后重启网关。使用 Compose 时需要重建服务。</p>
        <div class="variables">
          <div v-for="[key,tip] in variables" :key="key"><code>GATEPINE_OIDC_{{ key }}</code><span>{{ tip }}</span></div>
        </div>
      </li>
      <li>
        <h3>为成员绑定外部身份</h3>
        <p>编辑成员，选择「绑定 SSO」，填写身份平台签发的 sub 并选择角色。保存后，在独立浏览器窗口验证登录与权限。</p>
      </li>
    </ol>
    <aside><ShieldCheck :size="16"/>保留一个可用的本地管理员账号。请勿在控制台草案或日志中填写客户端密钥。</aside>
  </Dialog>
</template>
<style scoped>
ol {list-style:none;counter-reset:stage;display:grid;gap:20px;padding:0;margin:0}
li {counter-increment:stage;position:relative;padding-left:34px;font-size:13px;color:var(--muted)}
li::before {content:counter(stage);position:absolute;top:-1px;left:0;width:24px;height:24px;display:grid;place-items:center;font-weight:650;color:var(--blue);background:var(--soft);border-radius:50%}
h3 {font-size:14px;margin-bottom:4px;color:var(--text)}
code {font-size:12px;color:var(--navy);user-select:all}
.path,.variables {display:block;padding:6px 12px;border-radius:8px;background:var(--bg);margin-top:9px}
.variables div {display:flex;justify-content:space-between;gap:4px;flex-wrap:wrap;font-size:12px;padding-block:5px}
.variables div+div {border-top:1px solid var(--line)}
aside {display:flex;align-items:flex-start;gap:8px;font-size:12px;color:var(--navy);background:var(--soft);padding:12px;border-radius:9px}
@media(max-width:540px) {
  .variables,.path {margin-left:-34px}
  .variables div {flex-direction:column;gap:2px}
}
</style>
