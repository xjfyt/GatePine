import type { AiDecision, LogEntry } from '../../types'

// A status alone does not identify the component that produced it. In
// particular, 503 can originate in admission, scheduling or the application.
export function advice(row:LogEntry) {
  const { status, reason } = row
  switch (reason) {
    case 'upstream':
      if (row.grpcStatus === 'missing') return '未取得 gRPC 最终状态。核对上游的响应尾部和调用是否完整结束。'
      if (row.grpcStatus === 'invalid') return 'gRPC 最终状态格式或位置异常。核对响应头和尾部是否重复、缺失或包含非标准码。'
      if (row.grpcStatus === 'cancelled') return '客户端在 gRPC 调用结束前离开。检查调用时限和客户端断开记录。'
      if (row.grpcStatus && (row.grpcStatus !== '0' || status !== 200)) {
        return '网关取得了响应，但 gRPC 调用失败。请结合最终状态、请求 ID 和服务端记录核对原因。'
      }
      return status >= 400
        ? '上游返回了该错误。按时间、上游地址和请求 ID 核对后端访问记录。'
        : '网关取得了上游响应。需要进一步定位时，可用请求 ID 在上游关联同一次调用。'
    case 'upstream_error':
      return '网关未能完成与上游的通信。依次检查域名解析、目标端口、TLS 配置和后端连接日志。'
    case 'upstream_timeout':
      return '网关未在时限内取得响应头。对照后端响应时间、建连时间和本次请求的超时设置。'
    case 'service_busy':
      return '服务的在途名额已满。到「流量保护」核对并发上限、长流占用和累计拒绝。'
    case 'no_healthy':
      return '选择上游时没有可用节点。核对事发时的维护安排、主备设置和健康探测结果。'
    case 'idle_timeout':
      return '等待下一段上游正文超时。对照实际输出间隔与响应体空闲上限。客户端可能已经收到响应头。'
    case 'stream_error':
      return '响应流未正常结束。核对传输中断和流式协议终止事件。网关完成状态可能与已发送的响应头不同。'
    case 'cancelled':
      return '请求完成前被取消。核对客户端主动停止、超时设置和中间代理断开记录。这里无法确定断开方。'
    case 'plugin_denied':
      return '插件授权阶段未放行本次请求。核对凭据格式、当时绑定的插件版本、调用方权限和额度。'
    case 'plugin_unavailable':
      return '网关未能完成插件调用。检查插件进程、套接字、并发与报告名额和超时设置。'
    case 'udp_queue_full':
      return '此 UDP 会话的入站队列已满。核对数据报突发速率和上游的处理能力。'
    case 'udp_session_limit':
      return 'UDP 会话名额已满。核对并发来源数、会话空闲时间与连接上限。'
    case 'udp_receive_error':
      return 'UDP 监听器接收失败。按记录时间检查监听地址和系统运行日志。'
    case 'udp_reply_budget':
      return '等待发送的 UDP 回包已占满内存预算。检查回包突发流量和本机发送压力。'
    case 'udp_reply_timeout':
      return '网关在回包时限内未能向客户端发送 UDP 数据报。核对下行拥塞和本机发送缓冲。'
    case 'invalid_request':
      return '网关无法处理该请求。核对请求方法、Host、TLS 主机名、路径和正文格式。'
    case 'invalid_source':
      return '未能确认请求来源。核对监听器的可信代理列表与转发链。'
    case 'unmatched':
      return '未匹配到路由。使用相同监听器、域名、方法、路径和条件做路由试算。'
    case 'body_limit':
      return '请求体超出允许大小。核对该路由绑定的请求体上限和实际上传大小。'
    case 'forbidden':
      return row.service ? '服务的来源规则拒绝请求。检查可信来源和主服务、灰度服务各自的 IP 规则。'
        : '服务的来源规则拒绝请求。请核对可信来源和各服务的 IP 规则。聚合路由还需检查所有可选来源。'
    case 'preflight':
      return '网关处理了跨域预检。核对客户端需要的方法、请求头和允许的来源。'
    case 'policy':
      if (status === 429) return '策略限制了本次调用。对照请求速率、调用方窗口与额度。'
      if (status === 401) return '策略未通过身份校验。检查调用方是否使用仍有效的业务凭据。'
      return '请求在策略阶段结束。核对策略顺序、来源限制与跨域配置。'
    case 'static':
      return status >= 400
        ? '静态资源处理出错。检查挂载目录、文件读取权限、路径改写和单页应用回退。'
        : '网关按静态资源规则处理了请求。检查资源内容时请核对挂载目录。'
    case 'redirect':
      return '网关按重定向规则处理了请求。核对目标地址及状态码是否符合预期。'
    case 'ai':
      return '请求由 AI 路由处理。结合本次模型调度记录、模型授权和部署状态核对结果。'
    case 'aggregate':
      return '所有来源均已返回有效 JSON。此记录仅对应一次聚合请求。'
    case 'aggregate_partial':
      return '必需来源均成功，可选来源有缺失。响应中的 errors 列出了失败的来源与原因。'
    case 'aggregate_failed':
      return '聚合失败，未交付其他来源的数据。请核对响应中的 errors 和概览中的子请求统计。'
    case 'aggregate_busy':
      return '实例共享的聚合名额已满。请核对并发请求量和慢客户端的接收情况。'
    case 'aggregate_timeout':
      return '必需来源超时或聚合总时限已到。请核对插件耗时、服务超时设置和子请求统计。'
    case 'internal':
      return '网关内部处理失败。按时间和配置版本核对运行日志。'
    case 'shutdown':
      return '请求遇到网关停机。对照部署和停机时间，检查连接排空是否完成。'
  }
  if (!reason && ['TCP','UDP','TLS'].includes(row.method)) {
    return '这是四层转发事件。状态码用于网关内部统计，客户端可能未收到 HTTP 响应。请对照会话时间与两端日志。'
  }
  return '仅凭状态码无法确定处理环节。请按记录时间和已有标识核对网关与服务日志。'
}

export function decisionFor(row:LogEntry, recent?:readonly AiDecision[]) {
  if (!row.requestId || !row.revision || row.revision <= 0 || !row.route) return
  return recent?.find(item => row.requestId === item.requestId && row.revision === item.revision && row.route === item.route)
}
