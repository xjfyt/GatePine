import type { AiTarget, Service } from '../../types'

interface Preset {
  id:string
  name:string
  provider:AiTarget['provider']
  host:string
  basePath:string
  example?:string
  workspace?:boolean
  docs:string
}

export const presets:Preset[] = [
  {id:'deepseek',name:'DeepSeek',provider:'openai',host:'api.deepseek.com',basePath:'/',example:'deepseek-flash',
    docs:'https://api-docs.deepseek.com/'},
  {id:'bailian',name:'阿里云百炼 · 北京',provider:'openai',host:'cn-beijing.maas.aliyuncs.com',basePath:'/compatible-mode/v1',example:'qwen-plus',workspace:true,
    docs:'https://help.aliyun.com/zh/model-studio/compatibility-of-openai-with-dashscope'},
  {id:'ark',name:'火山方舟 · 北京',provider:'openai',host:'ark.cn-beijing.volces.com',basePath:'/api/v3',
    docs:'https://docs.volcengine.com/docs/ark/compatible-with-openai-sdk?lang=zh'},
  {id:'zhipu',name:'智谱 GLM',provider:'openai',host:'open.bigmodel.cn',basePath:'/api/paas/v4',example:'glm-5.4',
    docs:'https://docs.bigmodel.cn/cn/guide/start/quick-start'},
  {id:'kimi',name:'Kimi · 中国',provider:'openai',host:'api.moonshot.cn',basePath:'/v1',example:'kimi-k3.2-flash',
    docs:'https://platform.kimi.com/docs/api/chat'},
  {id:'siliconflow',name:'硅基流动 · 中国',provider:'openai',host:'api.siliconflow.cn',basePath:'/v1',
    docs:'https://docs.siliconflow.cn/docs/api/chat-completions-post'},
  {id:'qianfan',name:'百度千帆',provider:'openai',host:'qianfan.baidubce.com',basePath:'/v2',
    docs:'https://cloud.baidu.com/doc/qianfan-api/s/wmwbl48n4'},
  {id:'minimax',name:'MiniMax · 国际站',provider:'openai',host:'api.minimax.io',basePath:'/v1',
    docs:'https://platform.minimax.io/docs/api-reference/text-openai-api'},
  {id:'openai',name:'OpenAI',provider:'openai',host:'api.openai.com',basePath:'/v1',
    docs:'https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create/'},
  {id:'anthropic',name:'Anthropic',provider:'anthropic',host:'api.anthropic.com',basePath:'/v1',
    docs:'https://platform.claude.com/docs/en/api/messages/create'},
  {id:'gemini',name:'Google Gemini',provider:'gemini',host:'generativelanguage.googleapis.com',basePath:'/v1beta',
    docs:'https://aistudio.google.com/api-reference/generate-content'},
  {id:'mistral',name:'Mistral',provider:'openai',host:'api.mistral.ai',basePath:'/v1',example:'mistral-small-latest',
    docs:'https://docs.mistral.ai/api/endpoint/chat'},
  {id:'groq',name:'Groq',provider:'openai',host:'api.groq.com',basePath:'/openai/v1',
    docs:'https://console.groq.com/docs/openai'},
  {id:'openrouter',name:'OpenRouter',provider:'openai',host:'openrouter.ai',basePath:'/api/v1',
    docs:'https://openrouter.ai/docs/api/api-reference/chat/create-a-chat-completion'},
  {id:'together',name:'Together AI',provider:'openai',host:'api.together.ai',basePath:'/v1',
    docs:'https://docs.together.ai/docs/administration/api-keys'},
  {id:'fireworks',name:'Fireworks AI',provider:'openai',host:'api.fireworks.ai',basePath:'/inference/v1',
    docs:'https://docs.fireworks.ai/getting-started/quickstart'},
]

export function serviceFromPreset(preset:Preset, id:string, workspace:string):Service | undefined {
  if (preset.workspace && !/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(workspace)) return
  const host = preset.workspace ? workspace + '.' + preset.host : preset.host
  return {
    id,note:preset.name + ' · 模型服务', protocol:'https', endpoints:[{host,port:443,weight:1,backup:false}],
    timeoutMs:120000,retries:0,healthPath:'',preserveHost:false,serverName:'',
  }
}
