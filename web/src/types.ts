export interface Listener {id:string;bind:string;port:number;protocol:string;certificateIds:string[];maxConnections:number}
export interface Endpoint {host:string;port:number;weight:number;backup:boolean}
export interface Service {id:string;protocol:string;endpoints:Endpoint[];healthPath:string;timeoutMs:number;retries:number;preserveHost:boolean;serverName:string}
export interface Route {id:string;listenerId:string;host:string;pathPrefix:string;methods:string[];headers:Record<string,string>;query:Record<string,string>;priority:number;action:string;serviceId:string;stripPrefix:boolean;mount:string;spa:boolean;redirect:string;policyIds:string[];idleSeconds:number}
export interface Certificate {id:string;certFile:string;keyFile:string}
export interface Policy {id:string;allowIps:string[];ratePerSecond:number;maxBodyBytes:number;apiKeyEnv:string;corsOrigin:string;requestHeaders:Record<string,string>;responseHeaders:Record<string,string>}
export interface Config {listeners:Listener[];services:Service[];routes:Route[];certificates:Certificate[];policies:Policy[]}
export type Role = 'admin'|'operator'|'viewer'
export interface Context {
 page:string;config:Config;revision:number;username:string;role:Role;dirty:boolean;
 api:<T=any>(path:string,method?:string,body?:unknown)=>Promise<T>;
 toast:(message:string,type?:'success'|'error'|'info')=>void;
 reload:()=>Promise<void>;navigate:(page:string)=>void;
}

export interface Identity { username: string; role: Role }
export interface Session extends Identity { token: string }
export interface Status { initialized: boolean; version: string; requiresBootstrapToken?: boolean }
export interface Revision { ready?:boolean; revision: number; config: Config }
export interface Preview { config?: Config; changes: string[]; warnings: string[] }
export interface LogEntry { time: string; route: string; method: string; status: number; durationMs: number; upstream: string }
interface Counters { requests: number; errors: number; bytesIn: number; bytesOut: number }
export interface GatewayMetrics extends Counters {
  ready?: boolean
  active: number; uptimeSeconds: number; p95Ms: number; p99Ms: number; rssBytes: number
  series: Array<Counters & {time: string}>
  routes: Array<Counters & {id: string}>
  logs: LogEntry[]
  health: Array<{service: string; endpoint: string; healthy: boolean}>
}
