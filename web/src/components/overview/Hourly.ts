import type { HourlyStatus } from '../../types'

export interface HourSummary {
  requests:number; errors:number; bytesIn:number; bytesOut:number; httpSamples:number
  httpAvgMs:number|null; httpP95Ms:number|null; httpP99Ms:number|null
}
export interface Hour {
  time:string; state:'complete'|'partial'|'missing'
  observedMinutes:number; completeMinutes:number
  summary:HourSummary|null
}
export interface HourlyReport extends HourlyStatus {series:Hour[]}

export const windows = (retention:number) => [24,168].filter(n => n < retention).concat(retention)
// The last row is always the hour in progress at the server, even if that
// hour has no samples yet or the latest successful snapshot is older.
export const comparisonHours = 24 * 2 + 1
export function queryHours(range:number, retention:number, compare:boolean) {
  const minimum = compare && retention >= comparisonHours ? comparisonHours : 0
  return Math.min(retention,Math.max(range,minimum))
}
export const coverage = {complete:'完整',partial:'部分',missing:'缺口'}
export const kinds = {
  请求量: [['requests','请求','#2968e1'],['errors','错误','#d36048']],
  流量: [['bytesIn','入站','#188981'],['bytesOut','出站','#2968e1']],
  'HTTP 延迟': [['httpP95Ms','P95','#2968e1'],['httpP99Ms','P99','#8262d8']],
} as const
export type HourView = keyof typeof kinds
export type HourField = typeof kinds[HourView][number][0]
export const utc = (date:string) => new Date(date).toISOString().slice(0,16).replace('T',' ')

// Only visible columns determine the scale. Keep nulls in place so neither
// a gap nor an hour with no HTTP samples becomes an artificial zero.
export function hourlyPlot(rows:Hour[], kind:HourView, single?:HourField) {
  const all = kinds[kind]
  const chosen = all.find(([field]) => field === single)
  const fields = chosen ? [chosen] : all
  const values = fields.map(([key]) => rows.map(row => row.summary?.[key] ?? null))
  let peak = 0
  for (const line of values) for (const sample of line) if (sample !== null) peak = Math.max(peak,sample)
  return { fields, values, peak }
}

// Reject incomplete responses instead of drawing unknown hours as idle or
// joining non-adjacent hours. This also catches a retention change during GET.
const valid = (n:number) => Number.isInteger(n) && n >= 0
const timestamp = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d{1,3})?(?:Z|[+-]\d\d:\d\d)$/
export function checked(report:HourlyReport, retention:number, hours:number) {
  if (!report?.enabled || report.retentionHours !== retention ||
      !['starting','ready','degraded'].includes(report.status) ||
      ![report.clockSkews,report.writeFailures,report.droppedMinutes].every(valid) ||
      !Array.isArray(report.series) ||
      report.series.length !== (report.updatedAt === null ? 0 : Math.min(hours,retention)) ||
      (report.updatedAt !== null && !Number.isFinite(Date.parse(report.updatedAt)))) return false
  return validRows(report.series)
}
function validRows(rows:Hour[]) {
  let last = NaN
  for (const row of rows) {
    if (typeof row?.time !== 'string' || !timestamp.test(row.time)) return false
    const epoch = Date.parse(row.time)
    if (!Number.isFinite(epoch) || epoch % 3600000 || (Number.isFinite(last) && epoch-last !== 3600000)) return false
    last = epoch
    const {observedMinutes:n,completeMinutes:c,state,summary:s} = row
    if (!valid(n) || !valid(c) || c > n || n > 60) return false
    if (state !== (n === 0 ? 'missing' : c === 60 ? 'complete' : 'partial')) return false
    if (n === 0 && s === null) continue
    if (!n || !s || ![s.requests,s.errors,s.bytesIn,s.bytesOut,s.httpSamples].every(valid)) return false
    if (![s.httpAvgMs,s.httpP95Ms,s.httpP99Ms].every(ms => s.httpSamples
      ? ms !== null && Number.isFinite(ms) && ms >= 0 : ms === null)) return false
  }
  return true
}

// Serialize only fixed fields in their original units. Keep missing values
// blank. Never copy any raw timestamp or additional API field to the file.
export function hourlyCsv(rows:Hour[]) {
  if (!rows.length || rows.length>744 || !validRows(rows)) throw new RangeError('invalid hourly data')
  const lines = ['timeUtc,currentHour,state,observedMinutes,completeMinutes,requests,errors,bytesIn,bytesOut,httpSamples,httpAvgMs,httpP95Ms,httpP99Ms']
  let last = ''
  for (const [index,row] of rows.entries()) {
    last = new Date(row.time).toISOString().replace('.000Z','Z')
    if (!/^\d{4}-/.test(last)) throw new RangeError('invalid UTC year')
    const s = row.summary
    const counters = [s?.requests,s?.errors,s?.bytesIn,s?.bytesOut,s?.httpSamples]
    if (s && !counters.every(Number.isSafeInteger)) throw new RangeError('unsafe counter')
    lines.push([last,index===rows.length-1 ? 1 : 0,row.state,row.observedMinutes,row.completeMinutes,
      ...counters,s?.httpAvgMs,s?.httpP95Ms,s?.httpP99Ms].join(','))
  }
  const filename = 'gatepine-hourly-'+last.replace(/[-:]/g,'')+'-'+rows.length+'h.csv'
  return {filename,csv:lines.join('\r\n')+'\r\n'}
}

export function summarize(rows:Hour[]) {
  const hours = {complete:0,partial:0,missing:0}
  let requests=0, errors=0, bytesIn=0, bytesOut=0, httpSamples=0
  for (const {state,summary:s} of rows) {
    hours[state]++
    if (s) {
      requests += s.requests
      errors += s.errors
      bytesIn += s.bytesIn
      bytesOut += s.bytesOut
      httpSamples += s.httpSamples
    }
  }
  return {...hours,observed:hours.complete+hours.partial,requests,errors,bytesIn,bytesOut,httpSamples}
}

// Both totals must cover the same UTC slots. A partial hour on either side
// excludes its partner, even if both sides observed the same minute count.
export function compareDays(rows:Hour[]) {
  const window = rows.slice(-comparisonHours)
  if (window.length !== comparisonHours || !validRows(window)) return null
  const previous:Hour[] = [], latest:Hour[] = []
  let missing = 0, partial = 0
  for (let i=0; i<24; ++i) {
    const a = window[i], b = window[i+24]
    if (a.state==='missing' || b.state==='missing') missing++
    else if (a.state==='partial' || b.state==='partial') partial++
    else { previous.push(a); latest.push(b) }
  }
  return {
    start:utc(window[0].time), split:utc(window[24].time),
    missing,partial,matched:latest.length,
    totals:latest.length ? {latest:summarize(latest),previous:summarize(previous)} : null,
  }
}

export function selection(rows:Hour[], stamp?:string) {
  const chosen = stamp ? rows.findIndex(row => row.time === stamp) : -1
  if (chosen !== -1) return chosen
  // The current UTC hour can be missing before the first minute is flushed.
  for (let i=rows.length-1; i>=0; --i) if (rows[i].summary) return i
  return rows.length-1
}

export function spans(rows:Hour[]) {
  // Align coverage with the nearest line sample. The first and last
  // observations sit at the plot edges and take half the usual space.
  const runs:Array<{state:Hour['state']; width:number}> = []
  for (const [i,{state}] of rows.entries()) {
    const width = rows.length>1 && (i===0 || i===rows.length-1) ? .5 : 1
    const last = runs.at(-1)
    if (last?.state === state) last.width += width
    else runs.push({state,width})
  }
  return runs
}
