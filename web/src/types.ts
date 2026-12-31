export interface Listener {trustedProxies?:string[];id:string;bind:string;port:number;protocol:string;certificateIds:string[];maxConnections:number}
export interface Endpoint {host:string;port:number;weight:number;backup:boolean}
export interface Service {maxInFlight?:number;responseIdleMs?:number;note?:string;allowIps?:string[];denyIps?:string[];llm?:boolean;id:string;protocol:string;endpoints:Endpoint[];healthPath:string;timeoutMs:number;retries:number;preserveHost:boolean;serverName:string}
export interface Route {requestId?:boolean;exactPath?:boolean;canaryServiceId?:string;canaryPercent?:number;note?:string;rewritePrefix?:string;redirectCode?:number;id:string;listenerId:string;host:string;pathPrefix:string;methods:string[];headers:Record<string,string>;query:Record<string,string>;priority:number;action:string;serviceId:string;stripPrefix:boolean;mount:string;spa:boolean;redirect:string;policyIds:string[];idleSeconds:number}
export interface Certificate {id:string;certFile:string;keyFile:string}
export interface Consumer {id:string;note?:string;keyEnvs:string[];models:string[];rpm:number}
export interface Policy {consumers?:Consumer[];note?:string;removeRequestHeaders?:string[];removeResponseHeaders?:string[];denyIps?:string[];corsOrigins?:string[];corsCredentials?:boolean;corsMaxAge?:number;corsHeaders?:string[];id:string;allowIps:string[];ratePerSecond:number;maxBodyBytes:number;apiKeyEnv:string;corsOrigin:string;requestHeaders:Record<string,string>;responseHeaders:Record<string,string>}
export interface AiTarget {
  task?:''|'chat'|'embeddings'|'responses'; tpm?:number
  id:string; routeId:string; alias:string; provider:'openai'|'anthropic'|'gemini'; serviceId:string;
  model:string; basePath:string; keyEnv:string; priority:number; weight:number; maxConcurrency:number; rpm:number
}
export interface AiTargetMetrics {
  windowTokens?:number; windowRequests?:number; windowRemainingSeconds?:number; quotaLimited?:number
  id:string; requests:number; errors:number; active:number; limited:number; cooldownSeconds:number;
  inputTokens:number; outputTokens:number; usageSamples:number
}
export interface Config {aiTargets?:AiTarget[];listeners:Listener[];services:Service[];routes:Route[];certificates:Certificate[];policies:Policy[]}
export type Role = 'admin'|'operator'|'viewer'
export interface Context {
 page:string;config:Config;revision:number;username:string;role:Role;dirty:boolean;
 draftOwnerId?:string;sync:(current:Revision)=>void;
 api:<T=any>(path:string,method?:string,body?:unknown)=>Promise<T>;
 toast:(message:string,type?:'success'|'error'|'info')=>void;
 reload:()=>Promise<void>;navigate:(page:string)=>void;
}

export interface Identity { username: string; role: Role }
export interface Session extends Identity { token: string }
export interface Status { initialized: boolean; version: string; requiresBootstrapToken?: boolean; oidc?: {issuer:string;label:string;loginUrl:string} }
export interface Revision { ready?:boolean; revision: number; config: Config }
export interface Preview { trustedProxyChanges?:string[]; config?: Config; changes: string[]; warnings: string[] }
export interface LogEntry { requestId?:string;reason?:string;canary?:boolean; service?:string; revision?:number; time: string; route: string; method: string; status: number; durationMs: number; upstream: string }
interface Counters { requests: number; errors: number; bytesIn: number; bytesOut: number }
export interface LlmCounters extends Counters {
  inputTokens:number; outputTokens:number; usageSamples:number; streams:number; firstByteMs:number|null
}
export interface ConsumerMetrics {policy:string;consumer:string;rpm:number;windowRequests:number;requests:number;rejected:number}
export interface ServiceLimit {service:string;maxInFlight:number;responseIdleMs:number;inFlight:number;rejected:number;idleTimeouts:number}
export interface GatewayMetrics extends Counters {
  consumers?:ConsumerMetrics[]
  serviceLimits?:ServiceLimit[]
  ai?:{targets:AiTargetMetrics[]}
  services?:Array<Counters & {id:string;p95Ms:number}>
  apis?:Array<Counters & {route:string;method:string;p95Ms:number}>
  llm?:LlmCounters & {services:Array<LlmCounters & {id:string}>}
  ready?: boolean
  active: number; startedAt?: string; uptimeSeconds: number; p95Ms: number; p99Ms: number; rssBytes: number
  p50Ms?: number; p90Ms?: number; avgMs?: number; rps?: number
  statusCodes?: { success:number; redirect:number; clientError:number; serverError:number; other:number }
  protocols?: Array<{name:string;requests:number}>
  latencyBuckets?: Array<{leMs:number|null;count:number}>
  cpuPercent?: number|null
  connections?: {active:number;limit:number}
  series: Array<Counters & {time: string;p95Ms?:number}>
  routes: Array<Counters & {id: string}>
  logs: LogEntry[]
  health: Array<{service: string; endpoint: string; healthy: boolean}>
}
