import { createApp, type Component } from 'vue'
import './style.css'

async function start() {
  // Decide before loading the admin shell, its API client or session storage.
  const guest = /^\/site-view\/*$/.test(location.pathname)
  if (guest) {
    document.title = '临时站点查看 · GatePine'
    if (location.pathname!=='/site-view' || location.search || location.hash)
      history.replaceState(null,'','/site-view')
  }
  const root:Component = guest
    ? (await import('./components/site/SiteView.vue')).default
    : (await import('./App.vue')).default
  createApp(root).mount('#app')
}

void start().catch(()=>{
  document.querySelector('#app')!.textContent='页面加载失败，请刷新后重试。'
})
