const advice = {
  access: '检查续期账号的权限、密钥有效期及管理端口。',
  metadata: '检查已发布的证书、监听器绑定及域名是否与任务一致。',
  issue: '核对签发程序日志、域名验证和 DNS 或 HTTP 挑战。',
  inspect: '核对候选证书链、主机名、有效期和私钥是否匹配。',
  import: '核对证书导入权限、文件权限和证书材料。',
  preview: '查看待发布版本与预览警告，确认端口与域名的绑定。',
  publish: '先在发布历史中核对本次版本，再决定是否重试。',
  tls_rollback: '握手核验失败，已回滚配置。请验证原证书与目标入口。',
  rollback_unconfirmed: '回滚结果未确认。请立即核对当前配置版本和入口的实际证书。',
}
export type RenewalReport = { status:'unavailable' } | {
  version:1; id:string; attemptedAt:string; warning:boolean
  status:'checking'|'not_due'|'unchanged'|'deployed'|'failed'
  lastSuccessAt?:string; lastVerifiedAt?:string; nextCheckAt?:string
  revision?:number; errorCode?:keyof typeof advice
}

const stage = {
  checking:'检查中', not_due:'未到窗口', unchanged:'证书一致',
  deployed:'已发布', failed:'检查失败',
}
const grace = 30 * 60_000

export function renewalView(id:string, revision:number, data:RenewalReport, now:number) {
  if (data.status==='unavailable' || data.version!==1 || data.id!==id) {
    return {
      report:undefined, title:'报告不可用', attention:true, notes:[
        '未读到这张证书的有效报告。请确认已生成报告，检查续期任务的状态目录、挂载和网关读取权限。',
      ],
    }
  }

  // A periodic job reports its next check *after* the last attempt. A
  // completed one-shot run has no schedule, so age alone is inconclusive.
  const checking = data.status==='checking'
  const due = checking ? data.attemptedAt : data.nextCheckAt
  const overdue = !!due && now - Date.parse(due) > grace
  const historical = data.revision!==undefined && data.revision!==revision
  const unversioned = !checking && data.status!=='failed' && data.revision===undefined
  const failed = data.status==='failed'
  const notes:string[] = []
  if (failed)
    notes.push(data.errorCode && advice[data.errorCode] || '检查未完成，请查看外部续期任务的日志。')
  if (overdue) notes.push(checking
    ? '本轮已超过 30 分钟。刷新后若仍无结果，请检查续期进程和时钟。'
    : '距预计检查时间已超过 30 分钟。刷新后若仍未更新，请核对调度器与进程日志。')
  if (data.warning) notes.push('证书链已进入任务设置的到期预警期，请核对剩余天数。')
  if (historical) notes.push('这份报告对应其他版本，请单独核对当前版本和入口证书。')
  if (unversioned) notes.push('这份报告缺少配置版本。请核对入口实况和外部任务版本。')
  const needsVerification = data.status==='deployed' || data.status==='unchanged'
  const verified = needsVerification && data.lastVerifiedAt!==undefined && data.lastVerifiedAt===data.lastSuccessAt
  const missing = needsVerification && !verified
  if (missing) notes.push('本轮握手成功时间缺失或无法核对，请查看任务日志。')
  const tlsFailed = failed && (data.errorCode==='tls_rollback' || data.errorCode==='rollback_unconfirmed')
  return {
    title: failed ? '检查失败' : overdue ? '检查逾期' : data.warning ? '到期预警'
      : unversioned || missing ? '记录待核对' : historical ? '历史记录' : stage[data.status],
    attention: failed || overdue || data.warning || unversioned || missing,
    notes,
    report: {
      ...data, stage:stage[data.status], historical,
      deployment: data.status==='deployed' ? '已发布'
        : data.status==='not_due' || data.status==='unchanged' ? '无需发布'
        : failed && data.errorCode==='tls_rollback' ? '已回滚'
        : failed && data.errorCode==='rollback_unconfirmed' ? '回滚待确认'
        : failed && data.errorCode==='publish' ? '发布待确认'
        : checking ? '等待结果' : '未发布',
      handshake: verified ? '本轮通过' : missing ? '待确认' : tlsFailed ? '本轮失败' : checking ? '等待结果' : '本轮未验证',
    },
  }
}

export type RenewalView = ReturnType<typeof renewalView>
