export interface Listener {trustedProxies?:string[];id:string;bind:string;port:number;protocol:string;certificateIds:string[];maxConnections:number}
export interface Endpoint {drain?:boolean;host:string;port:number;weight:number;backup:boolean}
export type HostHeader = {mode:'requestName'|'requestAuthority'} | {mode:'fixed';value:string}
export interface Service {hostHeader?:HostHeader;aggregatePaths?:string[];healthHost?:string;attemptTimeoutMs?:number;maxInFlight?:number;responseIdleMs?:number;note?:string;allowIps?:string[];denyIps?:string[];llm?:boolean;id:string;protocol:string;endpoints:Endpoint[];healthPath:string;timeoutMs:number;retries:number;preserveHost:boolean;serverName:string}
export interface Affinity {source:'clientIp'|'consumer';sticky?:boolean}
export interface AggregateSource {name:string;serviceId:string;path:string;required?:boolean}
export interface Aggregate {timeoutMs?:number;sources:AggregateSource[]}
export interface Route {aggregate?:Aggregate;affinity?:Affinity;requestId?:boolean;exactPath?:boolean;canaryServiceId?:string;canaryPercent?:number;note?:string;rewritePrefix?:string;redirectCode?:number;redirectKeepQuery?:boolean;id:string;listenerId:string;host:string;pathPrefix:string;methods:string[];headers:Record<string,string>;query:Record<string,string>;priority:number;action:string;serviceId:string;stripPrefix:boolean;mount:string;spa:boolean;redirect:string;policyIds:string[];idleSeconds:number}
export interface Certificate {id:string;certFile:string;keyFile:string}
export interface Consumer {maxConcurrency?:number;tpm?:number;id:string;note?:string;keyEnvs:string[];models:string[];rpm:number}
export interface PluginBinding {id:string;timeoutMs:number;credential:string;report:boolean}
export interface Policy {plugin?:PluginBinding;consumers?:Consumer[];note?:string;removeRequestHeaders?:string[];removeResponseHeaders?:string[];denyIps?:string[];corsOrigins?:string[];corsCredentials?:boolean;corsMaxAge?:number;corsHeaders?:string[];id:string;allowIps:string[];ratePerSecond:number;maxBodyBytes:number;apiKeyEnv:string;corsOrigin:string;requestHeaders:Record<string,string>;responseHeaders:Record<string,string>}
export interface AiTarget {
  capabilities?:string[]
  task?:''|'chat'|'embeddings'|'responses'; tpm?:number
  id:string; routeId:string; alias:string; provider:'openai'|'anthropic'|'gemini'; serviceId:string;
  model:string; basePath:string; keyEnv:string; priority:number; weight:number; maxConcurrency:number; rpm:number
}
export interface AiDecision {
  requestId:string; route:string; revision:number; omitted:number
  events:Array<{id:string;reason:string;status?:number;cooldownSeconds?:number}>
}
export interface AiTargetMetrics {
  usageUnknown?:number; usageMissing?:number; usageCoverage?:number|null; usageLate?:number; cancelled?:number
  windowExcessTokens?:number; serviceBusy?:number; noHealthy?:number
  limitedReasons?:{rpm:number;tpm:number;concurrency:number;cooldown:number}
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
export interface LogEntry { requestId?:string;reason?:string;canary?:boolean; service?:string; revision?:number; time: string; route: string; method: string; status: number; grpcStatus?:string; durationMs: number; upstream: string }
interface Counters { requests: number; errors: number; bytesIn: number; bytesOut: number }
export interface LlmCounters extends Counters {
  activeStreams?:number; peakStreams?:number; completedStreams?:number; cancelledStreams?:number; failedStreams?:number
  usageUnknown?:number; usageCoverage?:number|null; firstContentSamples?:number; firstContentMs?:number|null
  firstContentP50Ms?:number|null; firstContentP95Ms?:number|null; durationP50Ms?:number|null; durationP95Ms?:number|null
  inputTokens:number; outputTokens:number; usageSamples:number; streams:number; firstByteMs:number|null
}
export interface ConsumerMetrics {concurrencyRejected?:number;tokenRejected?:number;lateUsage?:number;maxConcurrency?:number;tpm?:number;active?:number;windowTokens?:number;policy:string;consumer:string;rpm:number;windowRequests:number;requests:number;rejected:number}
export interface ServiceLimit {service:string;maxInFlight:number;responseIdleMs:number;inFlight:number;rejected:number;idleTimeouts:number}
export interface UpstreamPools {
  capacity:number; registered:number; created:number; evicted:number
  reactors:number; idleLimit:number; reserveCapacity:number; reserveInUse:number
}
export interface PluginMetrics {
  concurrencyLimit:number; inFlight:number; allowed:number; denied:number; unavailable:number; busy:number
  reportCapacity:number; reportPending:number; reportAcknowledged:number; reportFailed:number; reportRetries:number
}
export interface AggregateMetrics {
  limit:number; inUse:number; complete:number; partial:number; failed:number; cancelled:number; rejected:number
  sources:{ok:number;timeout:number;busy:number;unavailable:number;upstream:number;invalid_json:number;too_large:number}
}
export interface SessionMetrics {
  protocol:'TCP'|'TLS'|'UDP'|'WebSocket'; active:number; completed:number; avgMs:number; p95Ms:number
}
export interface GrpcMetrics {
  requests:number; errors:number; statuses:Array<{status:string;requests:number}>
}
export interface HttpMetrics {
  samples:number; avgMs:number; p50Ms:number; p90Ms:number; p95Ms:number; p99Ms:number
  latencyBuckets:Array<{leMs:number|null;count:number}>
}
export interface HourlyStatus {
  enabled:boolean; retentionHours:number; status:'disabled'|'starting'|'ready'|'degraded'
  updatedAt:string|null; writeFailures:number; droppedMinutes:number; clockSkews:number
}
export interface GatewayMetrics extends Counters {
  aggregate?:AggregateMetrics
  hourly?:HourlyStatus
  http?:HttpMetrics
  sessions?:SessionMetrics[]
  grpc?:GrpcMetrics
  revision?:number
  upstreamPools?:UpstreamPools
  plugins?:PluginMetrics
  consumers?:ConsumerMetrics[]
  serviceLimits?:ServiceLimit[]
  ai?:{targets:AiTargetMetrics[];recent?:AiDecision[]}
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
  series: Array<Counters & {time: string;p95Ms?:number;httpSamples?:number;httpP95Ms?:number}>
  routes: Array<Counters & {id: string}>
  logs: LogEntry[]
  health: Array<{service: string; endpoint: string; healthy: boolean; drain?:boolean; inFlight?:number}>
}
