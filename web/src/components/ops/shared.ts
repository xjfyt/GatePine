import { type WatchSource, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import type { Context } from '../../types'

export const roles = { admin: '管理员', operator: '运维人员', viewer: '观察者' }

const dateOptions = {year:'numeric',month:'2-digit',day:'2-digit'} as const
const shortFormat = new Intl.DateTimeFormat('zh-CN',dateOptions)
const longFormat = new Intl.DateTimeFormat('zh-CN',{
  ...dateOptions,hour:'2-digit',minute:'2-digit',second:'2-digit',hourCycle:'h23',
})
export function dateTime(input?: string, short = false) {
  const date = input ? Date.parse(input) : NaN
  return Number.isFinite(date) ? (short ? shortFormat : longFormat).format(date) : '—'
}

export function matches(keyword: string, ...fields: string[]) {
  const needle = keyword.trim().toLowerCase()
  return !needle || fields.some(value => value?.toLowerCase().includes(needle))
}

export const message = (err: unknown) => err instanceof Error ? err.message : '操作失败，请重新尝试'

/** Ignore stale responses after refresh, navigation, or a publish. */
export function useList<T>(ctx: Context, path: string) {
  const list = shallowRef<T[]>([])
  const loading = ref(false)
  const failed = ref('')
  let ticket = 0
  async function refresh() {
    const current = ++ticket
    loading.value = true
    failed.value = ''
    try {
      const rows = await ctx.api<T[]>(path)
      if (current === ticket) list.value = rows
    } catch (err) {
      if (current === ticket) failed.value = message(err)
    } finally {
      if (current === ticket) loading.value = false
    }
  }
  watch(() => ctx.revision, () => {
    list.value = []
    void refresh()
  }, { immediate: true })
  onBeforeUnmount(() => { ticket++ })
  return { list, loading, failed, refresh }
}

export const pageSize = 20
export function usePage(...filters: WatchSource[]) {
  const page = ref(1)
  watch(filters, () => { page.value = 1 })
  function visible<T>(items: T[]) {
    return items.slice((page.value - 1) * pageSize, page.value * pageSize)
  }
  return { page, visible }
}
