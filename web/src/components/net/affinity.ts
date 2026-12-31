import type { Affinity } from '../../types'

// Simulation and publish are in the initial shell. Keep this label independent
// of the larger, lazily loaded network editor and its validators.
export function affinityLabel(value: Affinity | undefined, rollout: boolean) {
  if (!value) return ''
  if (value.source === 'consumer') return '按调用方保持节点'
  if (!rollout) return '按来源 IP 保持节点'
  return '按来源 IP 分流 · ' + (value.sticky ? '保持节点' : '节点轮询')
}
