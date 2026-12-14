// 与后端的唯一通道：几条 REST 接口 + 一条 SSE 事件流。

import type {
  ChatMessage,
  ChatSummary,
  ConsoleAction,
  ConsoleNodes,
  ConsoleNodesBody,
  ConsoleNodesSaved,
  ConsoleOnebotResult,
  ConsoleOverview,
  ConsoleRuntime,
  ConsoleSettings,
  ContactsSnapshot,
  LoginAccount,
  LogLine,
  Session,
  UiEvent,
} from './types'

/** 口令存在本地：地址里带一次 `?token=` 之后就抹掉，免得留在书签里。 */
const TOKEN_KEY = 'nekyra-token'

export function token(): string {
  const url = new URL(window.location.href)
  const fromQuery = url.searchParams.get('token')
  if (fromQuery) {
    localStorage.setItem(TOKEN_KEY, fromQuery)
    url.searchParams.delete('token')
    window.history.replaceState({}, '', url.toString())
    return fromQuery
  }
  return localStorage.getItem(TOKEN_KEY) ?? ''
}

/** 口令写进本地：口令门禁页验证通过后调它。 */
export function setToken(value: string) {
  localStorage.setItem(TOKEN_KEY, value)
}

/** 清掉本地口令：口令失效时退回门禁页。 */
export function clearToken() {
  localStorage.removeItem(TOKEN_KEY)
}

/**
 * 口令不对（401）。
 *
 * 单独一个类型，是为了让上层能区分「口令错了」和「后端真出错」：
 * 前者该退回门禁页重新输入，后者该按普通错误提示。
 */
export class UnauthorizedError extends Error {
  constructor(message = '口令不对') {
    super(message)
    this.name = 'UnauthorizedError'
  }
}

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const headers = new Headers(init?.headers)
  const current = token()
  if (current) headers.set('x-nekyra-token', current)
  if (init?.body) headers.set('content-type', 'application/json')

  const response = await fetch(path, { ...init, headers })
  // 先认 401：这时候响应体是一句纯文本，走下面的 JSON 解析拿不到有用信息
  if (response.status === 401) throw new UnauthorizedError()
  if (!response.ok) {
    let message = `请求失败（${response.status}）`
    try {
      const body = (await response.json()) as { error?: string }
      if (body?.error) message = body.error
    } catch {
      // 响应体不是 JSON 就沿用状态码那句
    }
    throw new Error(message)
  }
  return (await response.json()) as T
}

export const api = {
  session: () => request<Session>('/api/session'),

  refreshQr: () => request<{ ok: boolean }>('/api/login/refresh', { method: 'POST' }),

  /** 本机存过的账号，登录页拿它做一键登录和自动登录开关。 */
  loginAccounts: () => request<LoginAccount[]>('/api/login/accounts'),

  /** 用已存账号免扫码登录。 */
  loginQuick: (uin: number) =>
    request<{ ok: boolean }>('/api/login/quick', {
      method: 'POST',
      body: JSON.stringify({ uin }),
    }),

  loginPassword: (uin: number, password: string) =>
    request<{ ok: boolean }>('/api/login/password', {
      method: 'POST',
      body: JSON.stringify({ uin, password }),
    }),

  loginAuto: (uin: number, enabled: boolean) =>
    request<{ ok: boolean }>('/api/login/auto', {
      method: 'POST',
      body: JSON.stringify({ uin, enabled }),
    }),

  logout: () => request<{ ok: boolean }>('/api/login/logout', { method: 'POST' }),

  contacts: () => request<ContactsSnapshot>('/api/contacts'),

  refreshContacts: () => request<ContactsSnapshot>('/api/contacts/refresh', { method: 'POST' }),

  chats: () => request<ChatSummary[]>('/api/chats'),

  /**
   * 会话列表「加载更多」：左栏滚到底时叫一次。
   * 后端没有游标，它做的是「把要的数量加大一档、重取整张表」，
   * 所以回来的是完整列表而不是增量；`more` 为 false 就说明到头了。
   */
  moreChats: () =>
    request<{ chats: ChatSummary[]; more: boolean }>('/api/chats/more', { method: 'POST' }),

  history: (scene: string, peer: number) =>
    request<ChatMessage[]>(`/api/chats/${scene}/${peer}`),

  /**
   * 从客户端现场拉一批历史并合流，只返回这一批（升序）。
   * `before` 给某条消息 id 就是以它为界往更早取，不给就是从最新往回。
   */
  pullHistory: (scene: string, peer: number, before?: string, count = 50) =>
    request<ChatMessage[]>('/api/chats/history', {
      method: 'POST',
      body: JSON.stringify({ scene, peer, before, count }),
    }),

  /** 置顶 / 取消置顶。 */
  setTop: (scene: string, peer: number, top: boolean) =>
    request<{ ok: boolean }>('/api/chats/top', {
      method: 'POST',
      body: JSON.stringify({ scene, peer, top }),
    }),

  send: (scene: string, peer: number, text: string) =>
    request<{ message_id: string }>('/api/messages', {
      method: 'POST',
      body: JSON.stringify({ scene, peer, text }),
    }),

  /** 按元素发：图片、文件这些没有纯文本形态的消息走这条。 */
  sendElements: (scene: string, peer: number, elements: unknown[]) =>
    request<{ message_id: string }>('/api/messages', {
      method: 'POST',
      body: JSON.stringify({ scene, peer, elements }),
    }),

  /** 先把文件传到后端临时目录，拿回来的 path 再当元素发出去。 */
  upload: async (file: File) => {
    const form = new FormData()
    form.append('file', file)
    const headers = new Headers()
    const current = token()
    if (current) headers.set('x-nekyra-token', current)
    // 这里不能设 content-type：multipart 的 boundary 要浏览器自己填
    const response = await fetch('/api/upload', { method: 'POST', headers, body: form })
    if (response.status === 401) throw new UnauthorizedError()
    if (!response.ok) {
      let message = `上传失败（${response.status}）`
      try {
        const body = (await response.json()) as { error?: string }
        if (body?.error) message = body.error
      } catch {
        // 不是 JSON 就沿用状态码那句
      }
      throw new Error(message)
    }
    return (await response.json()) as { path: string; name: string; size: number }
  },

  /** 戳一戳：私聊戳对方，群里要指到具体成员。 */
  poke: (scene: string, peer: number, user: number) =>
    request<{ ok: boolean }>('/api/poke', {
      method: 'POST',
      body: JSON.stringify({ scene, peer, user }),
    }),

  // ---- 控制台 ----

  /** 总览：版本、运行时长、登录态、各项计数 */
  consoleOverview: () => request<ConsoleOverview>('/api/console/overview'),

  /** 节点配置：配置文件里真正在用的值（含口令，这一页要能改） */
  consoleNodes: () => request<ConsoleNodes>('/api/console/nodes'),

  /** 保存节点配置：写回文件并热更，回执里列出需要重启的条目 */
  consoleSaveNodes: (body: ConsoleNodesBody) =>
    request<ConsoleNodesSaved>('/api/console/nodes', {
      method: 'POST',
      body: JSON.stringify(body),
    }),

  /** 调试台的动作清单 */
  consoleActions: () => request<{ actions: ConsoleAction[] }>('/api/console/actions'),

  /** 调试台：调用一条 OneBot 动作，原样返回响应 */
  consoleOnebot: (action: string, params: unknown) =>
    request<ConsoleOnebotResult>('/api/console/onebot', {
      method: 'POST',
      body: JSON.stringify({ action, params }),
    }),

  /** 日志：最近若干行（老的在前） */
  consoleLogs: (limit = 500) => request<{ lines: LogLine[] }>(`/api/console/logs?limit=${limit}`),

  /** 实时状态：主机资源、内核通道、OneBot 各端点的在线情况 */
  consoleRuntime: () => request<ConsoleRuntime>('/api/console/runtime'),

  /** 系统设置：当前生效的值，只读 */
  consoleSettings: () => request<ConsoleSettings>('/api/console/settings'),

  /** 调试动作：`more_recent` 再要一档会话，`clear_logs` 清空网页这份日志 */
  consoleDebug: (action: string) =>
    request<{ ok: boolean; count?: number }>('/api/console/debug', {
      method: 'POST',
      body: JSON.stringify({ action }),
    }),
}

/** 事件流的订阅者：App 收一条，转发给当前挂着的界面。 */
type Handler = (event: UiEvent) => void

const handlers = new Set<Handler>()

export const live = {
  on(handler: Handler): () => void {
    handlers.add(handler)
    return () => {
      handlers.delete(handler)
    }
  },
  emit(event: UiEvent) {
    handlers.forEach((handler) => handler(event))
  },
}

/** 打开事件流。返回一个关闭函数，断线由 EventSource 自己重连。 */
export function connect(onEvent: Handler): () => void {
  const current = token()
  const query = current ? `?token=${encodeURIComponent(current)}` : ''
  const source = new EventSource(`/api/events${query}`)

  source.onmessage = (message) => {
    try {
      onEvent(JSON.parse(message.data) as UiEvent)
    } catch {
      // 半条事件不值得打断整条流
    }
  }

  return () => source.close()
}
