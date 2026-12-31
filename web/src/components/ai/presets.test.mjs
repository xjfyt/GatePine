import assert from 'node:assert/strict'
import test from 'node:test'
import { presets, serviceFromPreset } from './presets.ts'
import { keyName, providerOrigin } from './targets.ts'

test('chat presets keep provider-specific API prefixes and exact origin bindings', () => {
  const endpoints = {
    siliconflow: 'https://api.siliconflow.cn/v1/chat/completions',
    qianfan: 'https://qianfan.baidubce.com/v2/chat/completions',
    minimax: 'https://api.minimax.io/v1/chat/completions',
    openrouter: 'https://openrouter.ai/api/v1/chat/completions',
    together: 'https://api.together.ai/v1/chat/completions',
    fireworks: 'https://api.fireworks.ai/inference/v1/chat/completions',
  }
  for (const [id, expected] of Object.entries(endpoints)) {
    const preset = presets.find(p => p.id === id)
    assert.equal(preset?.provider, 'openai', id)
    const service = serviceFromPreset(preset, 'ai-' + id, 'unused')
    const origin = providerOrigin(service)
    assert.equal(origin, new URL(expected).origin + ':443')
    assert.equal(new URL(origin + preset.basePath + '/chat/completions').href, expected)
  }
})

test('preset selection generates distinct valid environment variable names', () => {
  const names = new Set()
  for (const preset of presets) {
    const name = 'GATEPINE_AI_' + preset.id.toUpperCase()
    for (const variable of [name, name + '_ORIGIN']) {
      assert.ok(keyName(variable), variable)
      assert.ok(!names.has(variable), variable)
      names.add(variable)
    }
  }
})
