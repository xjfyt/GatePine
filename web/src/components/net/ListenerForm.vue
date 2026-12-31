<script setup lang="ts">
import { computed, ref } from 'vue'
import { ShieldCheck } from 'lucide-vue-next'
import type { Config, Listener } from '../../types'
import { checkListener, parseIpList, trustedProxyIssue } from './resources'

const props = defineProps<{ config: Config, initial?: Listener }>()
const emit = defineEmits<{ save:[value:Listener], cancel:[] }>()
const value = ref<Listener>(props.initial ? JSON.parse(JSON.stringify(props.initial)) : {
  id: '', bind:'127.0.0.1', protocol:'http', port:8080, certificateIds:[], maxConnections:0,
})
const error = ref('')
const http = computed(() => ['http','https'].includes(value.value.protocol))
const proxyInput = ref(value.value.trustedProxies?.join('\n') ?? '')
const proxies = computed(() => parseIpList(proxyInput.value))
const issue = computed(() => http.value ? trustedProxyIssue(proxies.value) : '')
const linked = computed(() => props.config.routes.filter(r => r.listenerId === props.initial?.id))
const certs = computed(() => new Set(props.config.certificates.map(c => c.id)))
const protocols: Record<string,string> = {
  http:'HTTP', https:'HTTPS · 终止 TLS', tcp:'TCP', udp:'UDP', tls:'TLS · SNI 透传'
}
function save() {
  const listener = {...value.value}
  if (listener.protocol !== 'https') listener.certificateIds = []
  if (http.value && proxies.value.length) listener.trustedProxies = proxies.value
  else delete listener.trustedProxies
  if (issue.value) return
  error.value = checkListener(listener, props.config, props.initial?.id)
  if (!error.value) emit('save', listener)
}
</script>

<template>
  <form class="net-form" @submit.prevent="save">
    <div class="net-grid">
      <label>监听器标识
        <input v-model.trim="value.id" placeholder="web-main" required maxlength="64" :readonly="!!initial">
      </label>
      <label>入口协议
        <select v-model="value.protocol">
          <option v-for="(name,key) in protocols" :key="key" :value="key">{{ name }}</option>
        </select>
      </label>
      <label>监听地址
        <input v-model.trim="value.bind" placeholder="127.0.0.1" required>
      </label>
      <label>端口
        <input v-model.number="value.port" type="number" min="1" max="65535" required>
      </label>
    </div>
    <div class="net-note">
      <span v-if="['0.0.0.0','::'].includes(value.bind)">当前绑定所有网卡，请确认允许访问的网络范围。</span>
      <span v-else-if="['127.0.0.1','::1'].includes(value.bind)">当前仅在本机可用。在容器内绑定回环地址时，宿主机无法通过端口映射访问。</span>
      Docker 对外提供服务时，还需为相应的 {{ value.protocol === 'udp' ? 'UDP' : 'TCP' }} 端口配置映射。
    </div>
    <label>{{ value.protocol === 'udp' ? '会话' : '连接' }}上限 · 0 使用默认值
      <input v-model.number="value.maxConnections" type="number" min="0" max="1000000" required>
    </label>
    <div v-if="value.protocol === 'https'" class="net-certs">
      <b>证书绑定</b>
      <p v-if="!config.certificates.length" class="net-note">请先到证书页面导入证书，再建立 HTTPS 监听。</p>
      <label v-for="id in value.certificateIds.filter(id => !certs.has(id))" :key="id" class="net-check">
        <input v-model="value.certificateIds" type="checkbox" :value="id">{{ id }} · 已失效，请取消绑定
      </label>
      <label v-for="cert in config.certificates" :key="cert.id" class="net-check">
        <input v-model="value.certificateIds" type="checkbox" :value="cert.id">{{ cert.id }}
      </label>
    </div>
    <section v-if="http" class="proxy-source">
      <h3 class="net-subtitle">
        <ShieldCheck :size="16" aria-hidden="true"/>来源 IP
        <span>{{ proxies.length ? proxies.length + ' / 64 项' : '使用直连地址' }}</span>
      </h3>
      <label>可信代理 IP 或网段
        <textarea v-model="proxyInput" rows="2" spellcheck="false" placeholder="例如 10.0.1.5 或 2001:db8:1::/64"
          :aria-invalid="!!issue" aria-describedby="proxy-help" @input="error=''"></textarea>
      </label>
      <div id="proxy-help" class="net-note">
        <p>只填写能覆盖或逐跳追加 X-Forwarded-For 的前置代理，每行一项。留空时忽略转发头。</p>
        <p v-if="proxies.length">直连方可信时，从右向左取首个不可信 IP，全部可信取最左项。缺失或格式异常返回 400，超过 16 跳或 1024 字节返回 431。</p>
      </div>
      <div v-if="issue" class="net-error" role="alert">{{ issue }}</div>
    </section>
    <p v-if="value.protocol === 'tcp'" class="net-note">适用于 SSH、数据库等通用 TCP 流量。在路由中绑定 TCP 上游服务。</p>
    <p v-if="value.protocol === 'tls'" class="net-note">通过 SNI 选择 TCP 服务，由后端终止 TLS。无法读取路径或修改请求头。</p>
    <p v-if="linked.length" class="net-note">关联 {{ linked.length }} 条路由，修改将同步影响 {{ linked.map(r => r.id).join('、') }}。</p>
    <div v-if="error && !issue" role="alert" class="net-error">{{ error }}</div>
    <div class="net-foot">
      <button type="button" class="btn" @click="emit('cancel')">取消</button>
      <button type="submit" class="btn primary">保存到草案</button>
    </div>
  </form>
</template>

<style scoped>
.net-certs{display:flex;flex-wrap:wrap;gap:12px;padding:14px;border-radius:10px;background:var(--soft,#edf3ff)}
.net-certs b{font-weight:600;width:100%}
.proxy-source{display:grid;gap:10px;padding-top:16px;border-top:1px solid var(--subline)}
.proxy-source h3 span{margin-left:auto;border-radius:6px;padding:2px 7px;background:var(--net-tone);color:var(--net-accent);font-weight:500;font-size:12px}
.proxy-source textarea{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;resize:vertical}
.proxy-source .net-note{font-size:12px}
.proxy-source .net-note p+p{margin-top:4px}
</style>
