// 后端结构的镜像。字段名与 crates/core 的模型一一对应，改后端记得同步这里。

export type Scene = 'private' | 'group'

export interface Account {
  uin: number
  nickname: string
}

export interface ContactId {
  scene: Scene
  peer: number
}

export interface Contact {
  id: ContactId
  name: string
  remark?: string | null
}

export interface Sender {
  uin: number
  nickname: string
  card?: string | null
}

/** 消息元素：与 Rust 侧的 `Element` 内部标签一致，`type` 区分种类。 */
export type Element =
  | { type: 'text'; text: string }
  | { type: 'at'; uin: number; name?: string | null }
  | { type: 'mention_all' }
  | { type: 'face'; id: string; big?: boolean }
  | {
      type: 'image'
      url?: string | null
      file?: string | null
      summary?: string | null
      sub_type?: number
    }
  | {
      type: 'voice'
      url?: string | null
      file?: string | null
      duration?: number | null
      magic?: boolean
    }
  | { type: 'video'; url?: string | null; file?: string | null; summary?: string | null }
  | { type: 'file'; name: string; url?: string | null; size?: number | null }
  | { type: 'reply'; id: string }
  | { type: 'json'; data: string }
  | { type: 'xml'; data: string }
  | { type: 'poke'; id: string }
  | { type: 'dice'; id: string }
  | { type: 'rps'; id: string }
  | {
      type: 'mface'
      emoji_id: string
      emoji_package_id?: string
      key?: string
      summary?: string | null
    }
  | { type: 'markdown'; content: string }
  | {
      type: 'music'
      kind: string
      id?: string | null
      url?: string | null
      audio?: string | null
      title?: string | null
      content?: string | null
      image?: string | null
    }
  | { type: 'contact'; kind: string; id: string }
  | { type: 'location'; lat: number; lon: number; title?: string; content?: string }
  | {
      type: 'share'
      url: string
      title?: string
      content?: string
      image?: string | null
    }
  | { type: 'forward'; id?: string | null; nodes?: unknown[] }
  | { type: 'anonymous'; ignore?: boolean }
  /** 系统提示（撤回、入群、拍一拍…）：一条居中的灰字，不是气泡 */
  | { type: 'tip'; text: string; brief?: string }

/** 登录页要显示的状态。 */
export interface LoginSnapshot {
  /** waiting 等客户端就绪 / scan 有二维码待扫 / online 已登录 / offline 掉线 */
  phase: 'waiting' | 'scan' | 'online' | 'offline'
  qrcode: string | null
  /** 二维码过期时刻（秒级时间戳） */
  expire_at: number
  account: Account | null
  message: string
}

/** 本机存过的账号，登录页用来一键免扫码登录。 */
export interface LoginAccount {
  uin: number
  nickname: string
  logged_in: boolean
  auto_login: boolean
}

export interface ChatMessage {
  id: string
  scene: Scene
  peer: number
  sender: number
  nickname: string
  time: number
  outgoing: boolean
  text: string
  elements: Element[]
}

export interface ChatSummary {
  scene: Scene
  peer: number
  name: string
  last_text: string
  /** 毫秒时间戳 */
  last_time: number
  unread: number
  is_top: boolean
  /** 消息免打扰：有未读时显示灰点而不是红点 */
  muted: boolean
  /** 收进群助手：归到「群助手」分组里，同样只显示灰点 */
  folded: boolean
}

export interface ContactsSnapshot {
  friends: Contact[]
  groups: Contact[]
}

export interface Session {
  login: LoginSnapshot
  self_id: number
}

/** 通知（灰条）的扁平结构，`kind` 说是什么事。 */
export interface NoticeData {
  kind: string
  scene?: Scene
  peer?: number
  user?: number
  target?: number
  /** 戳一戳的灰条原文（号码占位），展示时把号码换成昵称 */
  text?: string | null
  operator?: number
  duration?: number
  set?: boolean
  approve?: boolean
  message_id?: string
  time?: number
  file?: { id: string; name: string; size: number; url?: string | null }
}

export interface RequestData {
  kind: 'group' | 'friend'
  scene?: Scene
  peer?: number
  user?: number
  invite?: boolean
  comment?: string
  flag?: string
  time?: number
}

/** 后端推来的事件：`type` 是标签，`data` 是负载。 */
export type UiEvent =  | { type: 'message'; data: ChatMessage }
  /** 一批历史消息（回填或翻页补进来的），升序 */
  | { type: 'history'; data: { scene: Scene; peer: number; messages: ChatMessage[] } }
  /** 会话列表整份快照，后端已按「置顶优先 + 最近活跃」排好 */
  | { type: 'chats'; data: ChatSummary[] }
  | { type: 'notice'; data: NoticeData }
  | { type: 'request'; data: RequestData }
  | { type: 'login'; data: LoginSnapshot }
  | { type: 'contacts'; data: ContactsSnapshot }

/* ---------------- 控制台 ---------------- */

/** 控制台「总览」：一屏看完所有关键数字。 */
export interface ConsoleOverview {
  version: string
  /** 进程运行时长（秒） */
  uptime: number
  time: number
  phase: string
  message: string
  self_id: number
  account: Account | null
  chats: number
  unread: number
  folded: number
  friends: number
  groups: number
  /** 中枢里缓存的消息总条数 */
  messages: number
  /** 当前向内核要了多少条会话快照 */
  recent_limit: number
}

/** 一条 HTTP 上报目标：OneBot 当客户端，把事件 POST 到这个地址。 */
export interface HttpPostNode {
  enabled: boolean
  /** 回调地址，要以 http:// 或 https:// 开头 */
  url: string
  /** 上报时带 `Authorization: Bearer`，留空不带 */
  token: string
  timeout_ms: number
}

/** 一条反向 WebSocket 节点：OneBot 当客户端，主动连这个地址。 */
export interface ReverseWsNode {
  /** 上游地址，要以 ws:// 或 wss:// 开头 */
  url: string
  token: string
  /** 断线后隔多久重连 */
  reconnect_ms: number
}

/** 正向 WebSocket：复用 HTTP 端口，只控制开不开。 */
export interface WsNode {
  enabled: boolean
  token: string
}

/** HTTP 服务端：OneBot 当服务端，给外部框架调接口。 */
export interface HttpNode {
  enabled: boolean
  host: string
  port: number
  token: string
}

/** 保存节点配置时提交的那几段。 */
export interface ConsoleNodesBody {
  http: HttpNode
  ws: WsNode
  http_post: HttpPostNode[]
  reverse_ws: ReverseWsNode[]
  report_self: boolean
  heartbeat_ms: number
  post_format: string
}

/** 控制台「节点配置」：配置文件里真正在用的值。 */
export interface ConsoleNodes {
  qqnt: {
    /** 三项都可以不配：不配时后端自己探测，接口回 null */
    exe: string | null
    app_dir: string | null
    proxy_dll: string | null
    channel_port: number
  }
  onebot: {
    http: HttpNode
    ws: WsNode
    http_post: HttpPostNode[]
    reverse_ws: ReverseWsNode[]
    report_self: boolean
    heartbeat_ms: number
    post_format: string
  }
  webui: { host: string; port: number; token: string }
  log: { level: string; color: boolean }
  /** OneBot 端点是否已经起来：没起来时保存的改动要等下次启动 */
  live: boolean
}

/** 主机资源：数值一律是字节 / 百分比原值，单位换算在前端做。 */
export interface ConsoleHost {
  /** 整机 CPU 占用百分比，保留一位小数 */
  cpu: number
  cores: number
  /** 每个核心的占用百分比，与 cores 等长 */
  cpus: number[]
  memory_used: number
  memory_total: number
  /** 本进程的进程号 */
  pid: number
  /** 本进程常驻内存 */
  process_memory: number
  /** 本进程虚拟内存 */
  process_virtual: number
  disk_total: number
  disk_free: number
}

/** OneBot 端点此刻的连接情况。 */
export interface ConsoleRuntimeOneBot {
  /** 端点进程是否已经起来 */
  live: boolean
  /** 正向 WebSocket 当前连着的客户端数 */
  ws_clients: number
  /** HTTP 动作接口累计被调用次数 */
  http_requests: number
  http_post_ok: number
  http_post_err: number
  /** 反向 WebSocket：地址 → 此刻是否连着 */
  reverse: Record<string, boolean>
}

/** 控制台「实时状态」：和节点配置不同，这里全是「此刻」的值。 */
export interface ConsoleRuntime {
  host: ConsoleHost
  /** 内核通道（桥）是否连着 */
  kernel: boolean
  onebot: ConsoleRuntimeOneBot
}

/** 保存节点配置的回执。 */export interface ConsoleNodesSaved {
  ok: boolean
  /** 需要重启才生效的条目；空数组表示已全部热更 */
  restart: string[]
}

/** 调试台的一条动作。 */
export interface ConsoleAction {
  name: string
  desc: string
}

/** 调试台一次调用的结果。 */
export interface ConsoleOnebotResult {
  /** OneBot 动作的原始响应，前端直接展示 */
  response: unknown
  elapsed_ms: number
}

/** 控制台「系统设置」：只读，改动仍然写配置文件。 */
export interface ConsoleSettings {
  log: { level: string; color: boolean }
  onebot: { report_self: boolean; heartbeat_ms: number; post_format: string }
  webui: { host: string; port: number }
  note: string
}

/** 一行日志。 */
export interface LogLine {
  /** Unix 毫秒 */
  time: number
  text: string
}
