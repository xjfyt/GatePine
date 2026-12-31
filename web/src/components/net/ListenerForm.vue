<script setup lang="ts">
import { computed, ref } from 'vue'
import type { Config, Listener } from '../../types'
import { checkListener } from './resources'

const props = defineProps<{ config: Config, initial?: Listener }>()
const emit = defineEmits<{ save:[value:Listener], cancel:[] }>()
const value = ref<Listener>(props.initial ? JSON.parse(JSON.stringify(props.initial)) : {
  id: '', bind:'127.0.0.1', protocol:'http', port:8080, certificateIds:[], maxConnections:0,
})
const error = ref('')
const linked = computed(() => props.config.routes.filter(r => r.listenerId === props.initial?.id))
const certs = computed(() => new Set(props.config.certificates.map(c => c.id)))
const protocols: Record<string,string> = {
  http:'HTTP', https:'HTTPS · 终止 TLS', tcp:'TCP', udp:'UDP', tls:'TLS · SNI 透传'
}
function save() {
  const listener = {...value.value}
  if (listener.protocol !== 'https') listener.certificateIds = []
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
    <p v-if="value.protocol === 'tcp'" class="net-note">适用于 SSH、数据库等通用 TCP 流量。在路由中绑定 TCP 上游服务。</p>
    <p v-if="value.protocol === 'tls'" class="net-note">通过 SNI 选择 TCP 服务，由后端终止 TLS。无法读取路径或修改请求头。</p>
    <p v-if="linked.length" class="net-note">关联 {{ linked.length }} 条路由，修改将同步影响 {{ linked.map(r => r.id).join('、') }}。</p>
    <div v-if="error" role="alert" class="net-error">{{ error }}</div>
    <div class="net-foot">
      <button type="button" class="btn" @click="emit('cancel')">取消</button>
      <button type="submit" class="btn primary">保存到草案</button>
    </div>
  </form>
</template>

<style scoped>
.net-certs{display:flex;flex-wrap:wrap;gap:12px;padding:14px;border-radius:10px;background:var(--soft,#edf3ff)}
.net-certs b{font-weight:600;width:100%}
</style>
