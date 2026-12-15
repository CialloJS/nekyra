// 主界面：左侧竖排功能栏 + 会话列表 + 聊天区，布局照 QQNT。
//
// 数据只有两份：会话列表（后端按最近活跃排好）和当前会话的时间线。
// 实时事件从 `live` 上收，不在这一层再开一条流。

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { ImagePlus, Paperclip, Smile } from 'lucide-react'
import { api, live } from './api'
import { groupAvatar, userAvatar, userAvatarFallback } from './avatar'
import {
  ChatListSkeleton,
  ChatRowSkeleton,
  ContactListSkeleton,
  EarlierSkeleton,
  TimelineSkeleton,
} from './Skeleton'
import ConsolePage from './console'
import { useAppView } from './console/view'
import type {
  Account,
  ChatMessage,
  ChatSummary,
  Contact,
  ContactId,
  ContactsSnapshot,
  Element,
  LoginAccount,
  NoticeData,
  Scene,
} from './types'

/** 表情面板里的常用表情：够日常聊天用，不做全集（QQ 原生表情走 OneBot 的 face 元素，这里只放字符表情）。 */
const EMOJIS = [
  '😀', '😁', '😂', '🤣', '😊', '😇', '🙂', '😉',
  '😍', '🥰', '😘', '😜', '😎', '🤩', '🥳', '😏',
  '😒', '😞', '😔', '😟', '😣', '😫', '😩', '🥺',
  '😢', '😭', '😤', '😠', '😡', '🤯', '😳', '🥵',
  '🥶', '😱', '😨', '😰', '😥', '😓', '🤗', '🤔',
  '🤭', '🤫', '😶', '😐', '😑', '🙄', '😯', '😮',
  '😲', '🥱', '😴', '😪', '🤤', '😵', '🤐', '🤢',
  '🤮', '🤧', '😷', '🤒', '🤕', '🤑', '🤠', '😈',
  '🤡', '💩', '👻', '💀', '👽', '🤖', '🙈', '🙉',
  '🙊', '👋', '🤚', '✋', '👌', '✌️', '🤞', '🤝',
  '👍', '👎', '👏', '🙌', '🙏', '💪', '❤️', '🧡',
  '💛', '💚', '💙', '💜', '💔', '💯', '💥', '🎉',
  '🎊', '🎈', '🔥', '✨', '⭐', '🌙', '☀️', '🌈',
  '⚡', '❄️', '🌊', '🍎', '🍉', '🍊', '🍋', '🍇',
  '🍓', '🍑', '🍒', '🥝', '🍔', '🍟', '🍕', '🍿',
  '🍰', '🎂', '🍫', '🍬', '🍦', '☕', '🍵', '🍺',
]

interface Props {
  selfId: number
  account: Account | null
}

type Tab = 'chats' | 'friends' | 'groups'

/** 时间线上的一条：消息或灰条。 */
type Entry =
  | { kind: 'message'; data: ChatMessage }
  | { kind: 'notice'; text: string; time: number }

const EMPTY_CONTACTS: ContactsSnapshot = { friends: [], groups: [] }

export default function MainPage({ selfId, account }: Props) {
  // 整页切换：聊天 / 控制台。控制台是独立一屏，不是弹窗；
  // 停在哪一屏记在 hash 与本地存储里，刷新回来还是那一屏
  const [view, setView] = useAppView()
  const [tab, setTab] = useState<Tab>('chats')
  const [query, setQuery] = useState('')
  const [chats, setChats] = useState<ChatSummary[]>([])
  const [contacts, setContacts] = useState<ContactsSnapshot>(EMPTY_CONTACTS)
  const [active, setActive] = useState<ContactId | null>(null)
  // 窄屏（手机）下只显示一栏：会话列表 / 聊天。宽屏三栏同屏，这个状态被 CSS 忽略
  const [pane, setPane] = useState<'list' | 'chat'>('list')
  const [timeline, setTimeline] = useState<Entry[]>([])
  const [draft, setDraft] = useState('')
  const [sending, setSending] = useState(false)
  const [error, setError] = useState('')
  const [userMenu, setUserMenu] = useState(false)
  // 「更多账号」的子菜单：悬停/点按展开，里面是别的号与添加账号
  const [moreOpen, setMoreOpen] = useState(false)
  // 本机存过的账号，菜单打开时拉一次
  const [others, setOthers] = useState<LoginAccount[]>([])
  const [loggingOut, setLoggingOut] = useState(false)
  // 自己的头像：有号码就拉真头像，拉不到退回昵称首字
  const [selfBroken, setSelfBroken] = useState(false)
  // 「群助手」分组是否展开：收进群助手的会话默认折叠起来，点开才看得到
  const [assistantOpen, setAssistantOpen] = useState(false)
  // 三份数据各自「到货了没」：没到货时画骨架，到货了才敢说「真的空」
  const [chatsReady, setChatsReady] = useState(false)
  const [contactsReady, setContactsReady] = useState(false)
  const [timelineReady, setTimelineReady] = useState(false)
  // 输入区底部工具键：表情面板开关、上传发送中
  const [emojiOpen, setEmojiOpen] = useState(false)
  const [uploading, setUploading] = useState(false)
  // 戳一戳进行中：防连点
  const [poking, setPoking] = useState(false)
  const imageInputRef = useRef<HTMLInputElement | null>(null)
  const fileInputRef = useRef<HTMLInputElement | null>(null)

  const activeRef = useRef<ContactId | null>(null)
  activeRef.current = active
  // 昵称解析要在 live.on 的回调里用，而回调只注册一次：必须读 ref 才拿得到最新数据
  const contactsRef = useRef(contacts)
  contactsRef.current = contacts
  const accountRef = useRef(account)
  accountRef.current = account
  const timelineRef = useRef(timeline)
  timelineRef.current = timeline
  const chatsDataRef = useRef(chats)
  chatsDataRef.current = chats
  const bottomRef = useRef<HTMLDivElement | null>(null)
  const menuRef = useRef<HTMLDivElement | null>(null)
  // 窄屏抽屉：和桌面浮层共用 userMenu 这一个开关，点外面照样能收
  const drawerRef = useRef<HTMLDivElement | null>(null)
  const listRef = useRef<HTMLDivElement | null>(null)
  // 已经拿哪些消息 id 当过游标：同一游标只请求一次，防止接口回同一批时死循环
  const pulledRef = useRef(new Set<string>())
  // 往上翻页：正在拉更早的，以及当前会话是否已经到底
  const [loadingMore, setLoadingMore] = useState(false)
  const [noMore, setNoMore] = useState(false)
  // 左栏会话列表的「加载更多」：滚到底再向客户端要更早的会话
  const chatsRef = useRef<HTMLDivElement | null>(null)
  // 刚才是从好友/群列表点进来的：下一个 effect 要把会话列表滚到那一行
  const focusRef = useRef(false)
  const [loadingMoreChats, setLoadingMoreChats] = useState(false)
  const [noMoreChats, setNoMoreChats] = useState(false)
  // 同步的防重入标记，见 loadMoreChats
  const loadingMoreChatsRef = useRef(false)
  // 右键菜单，两种来源共用一个状态（关闭逻辑也只有一份）：
  // - 会话行的置顶菜单：带 top，没有 user
  // - 消息头像的戳一戳菜单：带 user（要戳的人），没有 top
  const [ctxMenu, setCtxMenu] = useState<{
    scene: Scene
    peer: number
    top?: boolean
    user?: number
    x: number
    y: number
  } | null>(null)

  const same = (left: ContactId | null, right: { scene: Scene; peer: number }) =>
    !!left && left.scene === right.scene && left.peer === right.peer

  /** 点开一个会话：宽屏只是选中，窄屏还要把单栏从列表切到聊天。 */
  const openChat = (id: ContactId) => {
    setActive(id)
    setPane('chat')
  }

  /** 会话显示名：联系人表里优先备注，没有就退到号码。 */
  const nameOf = useCallback(
    (contact: { scene: Scene; peer: number }) => {
      const list = contact.scene === 'group' ? contacts.groups : contacts.friends
      const found = list.find((item) => item.id.peer === contact.peer)
      if (!found) return String(contact.peer)
      return found.remark?.trim() || found.name || String(contact.peer)
    },
    [contacts],
  )

  /** 号码 → 显示名：自己用登录昵称，好友优先备注，再退到会话名/时间线昵称/号码。 */
  const nameOfUin = useCallback(
    (uin: number | undefined) => {
      if (!uin) return ''
      if (uin === selfId || uin === accountRef.current?.uin) {
        return accountRef.current?.nickname?.trim() || '我'
      }
      const found = contactsRef.current.friends.find((item) => item.id.peer === uin)
      if (found) return found.remark?.trim() || found.name || String(uin)
      const row = chatsDataRef.current.find((item) => item.scene === 'private' && item.peer === uin)
      if (row?.name && row.name !== String(uin)) return row.name
      for (const entry of timelineRef.current) {
        if (entry.kind === 'message' && entry.data.sender === uin && entry.data.nickname) {
          return entry.data.nickname
        }
      }
      return String(uin)
    },
    [selfId],
  )

  /**
   * 把一批消息并进时间线：同 id 只留一条，整体按时间升序。
   * 实时消息和历史批次可能重叠、也可能先后颠倒，统一从这里过一遍。
   */
  const merge = useCallback((prev: Entry[], batch: ChatMessage[]): Entry[] => {
    const seen = new Set<string>()
    const messages: ChatMessage[] = []
    for (const entry of prev) {
      if (entry.kind !== 'message' || seen.has(entry.data.id)) continue
      seen.add(entry.data.id)
      messages.push(entry.data)
    }
    for (const message of batch) {
      if (seen.has(message.id)) continue
      seen.add(message.id)
      messages.push(message)
    }
    const rows: Entry[] = [
      ...messages.map((data) => ({ kind: 'message' as const, data })),
      ...prev.filter((entry) => entry.kind === 'notice'),
    ]
    // 秒和毫秒可能混在一起（灰条通知是秒，个别消息是毫秒），比较前先归一
    const stamp = (entry: Entry) => {
      const value = entry.kind === 'message' ? entry.data.time : entry.time
      return value && value < 1e12 ? value * 1000 : value
    }
    return rows.sort((left, right) => stamp(left) - stamp(right))
  }, [])

  /**
   * 翻页接口的兼容层：内核原生消息是 `{contact, sender, timestamp}` 的嵌套形状，
   * 网页只认扁平结构。后端已经统一成扁平，这里兜住还没重启的旧进程。
   */
  const flatten = useCallback(
    (raw: unknown[]): ChatMessage[] =>
      raw.map((item) => {
        const row = item as Record<string, any>
        if (!row || typeof row !== 'object' || !('contact' in row)) return item as ChatMessage
        const elements = (row.elements ?? []) as ChatMessage['elements']
        return {
          id: String(row.id ?? ''),
          scene: row.contact.scene,
          peer: row.contact.peer,
          sender: row.sender?.uin ?? 0,
          nickname: row.sender?.nickname ?? '',
          time: Number(row.timestamp ?? 0),
          outgoing: row.sender?.uin === (account?.uin || selfId) && (account?.uin || selfId) !== 0,
          text: elements
            .filter((element) => element.type === 'text')
            .map((element) => (element.type === 'text' ? element.text : ''))
            .join(''),
          elements,
        }
      }),
    [account?.uin, selfId],
  )

  // ---- 初次加载 ----
  useEffect(() => {
    let alive = true
    ;(async () => {
      try {
        const list = await api.chats()
        if (alive) {
          setChats(list)
          // 初次拉到就算「到货」了：哪怕一条会话都没有，也该收掉骨架去显示空态，
          // 否则「骨架一直转」和「还没有会话」会同时出现
          setChatsReady(true)
        }
      } catch (err) {
        if (alive) {
          setError((err as Error).message)
          // 出错也要收骨架，不然左栏永远停在加载态，看不出是失败了
          setChatsReady(true)
        }
      }
      try {
        const snapshot = await api.contacts()
        if (alive) setContacts(snapshot)
        // 缓存可能是空的，顺手让后端重拉一遍
        if (alive && snapshot.friends.length === 0 && snapshot.groups.length === 0) {
          const fresh = await api.refreshContacts()
          if (alive) setContacts(fresh)
        }
      } catch {
        // 联系人拉不到不影响看消息
      } finally {
        // 好友/群列表也同理：拉完（成功或失败）就收掉骨架，
        // 空列表要显示空态而不是一直转
        if (alive) setContactsReady(true)
      }
    })()
    return () => {
      alive = false
    }
  }, [])

  // ---- 实时事件 ----
  useEffect(() => {
    return live.on((event) => {
      if (event.type === 'message') {
        const message = event.data
        const mine = same(activeRef.current, message)
        setChats((prev) => {
          const known = prev.find((item) => same(item, message))
          const row: ChatSummary = {
            scene: message.scene,
            peer: message.peer,
            name: known?.name ?? nameOf(message),
            last_text: message.text || '[消息]',
            last_time: message.time,
            unread: mine || message.outgoing ? 0 : (known?.unread ?? 0) + 1,
            is_top: known?.is_top ?? false,
            muted: known?.muted ?? false,
            folded: known?.folded ?? false,
          }
          // 来了消息的会话往前挪，但挪不进置顶区：置顶的永远在上面，它最多
          // 排到置顶块之后的第一位。排序规则跟后端推的那份快照一致——
          // 置顶优先，其次按最后活跃时间倒序。
          return [row, ...prev.filter((item) => !same(item, message))].sort((left, right) =>
            left.is_top === right.is_top
              ? right.last_time - left.last_time
              : left.is_top
                ? -1
                : 1,
          )
        })
        if (mine) {
          setTimeline((prev) => merge(prev, [message]))
        }
        return
      }
      // 一批历史（回填或翻页补进来的）：当前会话就直接并进时间线
      if (event.type === 'history') {
        const { scene, peer, messages } = event.data
        if (same(activeRef.current, { scene, peer })) {
          setTimeline((prev) => merge(prev, messages))
        }
        return
      }
      // 会话列表整份快照：后端已经按置顶 + 最近活跃排好，直接换
      if (event.type === 'chats') {
        setChats(event.data)
        setChatsReady(true)
        return
      }
      if (event.type === 'notice') {
        const notice = event.data
        if (!notice.scene || !same(activeRef.current, { scene: notice.scene, peer: notice.peer ?? 0 })) {
          return
        }
        setTimeline((prev) => [
          ...prev,
          { kind: 'notice', text: noticeText(notice, nameOfUin, selfId), time: notice.time ?? 0 },
        ])
        return
      }
      if (event.type === 'contacts') {
        setContacts(event.data)
        setContactsReady(true)
      }
    })
  }, [nameOf, nameOfUin, merge])

  // ---- 打开会话 ----
  useEffect(() => {
    if (!active) {
      setTimeline([])
      return
    }
    let alive = true
    setError('')
    setNoMore(false)
    setLoadingMore(false)
    setTimelineReady(false)
    // 切会话先把上一条会话的消息清掉，否则会先闪一眼别人的聊天记录
    setTimeline([])
    pulledRef.current.clear()
    api
      .history(active.scene, active.peer)
      .then(async (list) => {
        if (!alive) return
        let first = list
        // 中枢里还没有这段历史（回填没轮到或没跑完）：现场让后端从客户端拉一批
        if (first.length === 0) {
          const raw = await api.pullHistory(active.scene, active.peer).catch(() => [])
          if (!alive) return
          first = flatten(raw)
        }
        setTimeline(first.map((data) => ({ kind: 'message' as const, data })))
        setTimelineReady(true)
        // 打开即已读
        setChats((prev) =>
          prev.map((item) => (same(item, active) ? { ...item, unread: 0 } : item)),
        )
      })
      .catch((err) => {
        if (alive) {
          setError((err as Error).message)
          // 出错也得把骨架收掉，不然一直闪
          setTimelineReady(true)
        }
      })
    return () => {
      alive = false
    }
  }, [active])

  /** 往上翻：以当前最早那条消息为游标，向前拉一批补到顶部。 */
  const loadEarlier = useCallback(async () => {
    if (!active || loadingMore || noMore) return
    const first = timeline.find((entry) => entry.kind === 'message')
    if (!first || first.kind !== 'message') return
    // 这个游标已经拉过还是没长出新东西：说明到头了
    if (pulledRef.current.has(first.data.id)) {
      setNoMore(true)
      return
    }
    pulledRef.current.add(first.data.id)
    setLoadingMore(true)
    const box = listRef.current
    // 记下补之前的高度，补完把滚动位置往下推同样的量，视口不跳
    const height = box?.scrollHeight ?? 0
    try {
      const batch = flatten(await api.pullHistory(active.scene, active.peer, first.data.id))
      // 内核按「原始条数」取，灰条与空消息会被解析层丢掉，所以一批天然可能少于
      // 请求的 50 条（实测要 50 只回来 46）。拿「不足一批」当到头信号，翻页第一下
      // 就会把自己锁死——真正的到头信号只有一个：这一批里没有一条是新的。
      const have = new Set<string>()
      for (const entry of timeline) if (entry.kind === 'message') have.add(entry.data.id)
      if (!batch.some((item) => !have.has(item.id))) {
        setNoMore(true)
        return
      }
      setTimeline((prev) => merge(prev, batch))
      // 等 React 把新节点画出来，再把视口推回去
      requestAnimationFrame(() => {
        requestAnimationFrame(() => {
          if (box) box.scrollTop = box.scrollHeight - height
        })
      })
    } catch (err) {
      setError((err as Error).message)
    } finally {
      setLoadingMore(false)
    }
  }, [active, loadingMore, noMore, timeline, merge])

  /**
   * 左栏滚到底：向客户端再要一批会话。
   *
   * 客户端的最近会话接口没有游标，后端做的是「把最近 N 条里的 N 加大一档、
   * 重取整张表」，所以回来的是完整列表而不是增量，直接整份替换。
   * `more` 为 false 就是真到头了，之后不再问。
   */
  const loadMoreChats = useCallback(async (): Promise<boolean> => {
    // 用 ref 防重入：state 是异步更新的，连续调用时第二下会读到旧的 false
    if (loadingMoreChatsRef.current || noMoreChats) return false
    loadingMoreChatsRef.current = true
    setLoadingMoreChats(true)
    try {
      const before = chats.length
      const result = await api.moreChats()
      setChats(result.chats)
      setNoMoreChats(!result.more)
      // 返回「有没有变多」：定位逻辑靠它判断要不要再要一档
      return result.chats.length > before
    } catch (err) {
      setError((err as Error).message)
      return false
    } finally {
      loadingMoreChatsRef.current = false
      setLoadingMoreChats(false)
    }
  }, [noMoreChats, chats.length])

  // 定位逻辑里要用最新的 loadMoreChats，但不想让它进 effect 依赖
  // （依赖它的话，每加载一档 chats 变化都会重建 effect，把正在跑的循环取消掉）
  const loadMoreRef = useRef(loadMoreChats)
  useEffect(() => {
    loadMoreRef.current = loadMoreChats
  }, [loadMoreChats])

  // 新消息落到最底下；往上翻页补进来的历史不打断视口
  const lastSeenRef = useRef('')
  useEffect(() => {
    const last = timeline.filter((entry) => entry.kind === 'message').pop()
    const id = last && last.kind === 'message' ? last.data.id : ''
    if (id === lastSeenRef.current) return
    lastSeenRef.current = id
    bottomRef.current?.scrollIntoView({ block: 'end' })
  }, [timeline])

  // 内容不满一屏时没有滚动条，滚动事件永远触发不了：打开会话后主动补一批
  useEffect(() => {
    const box = listRef.current
    if (!box || !active || loadingMore || noMore) return
    if (box.scrollHeight <= box.clientHeight + 8) void loadEarlier()
  }, [timeline, active, loadingMore, noMore, loadEarlier])

  // 头像菜单点外面就收起来；收起时顺手把子菜单也归位
  useEffect(() => {
    if (!userMenu) {
      setMoreOpen(false)
      return
    }
    // 菜单开着才拉一次账号列表：「更多账号」的子菜单要列出别的号
    let alive = true
    api
      .loginAccounts()
      .then((list) => {
        if (alive) setOthers(list)
      })
      .catch(() => {
        if (alive) setOthers([])
      })
    const close = (event: MouseEvent) => {
      if (!(event.target instanceof Node)) return
      if (
        !menuRef.current?.contains(event.target) &&
        !drawerRef.current?.contains(event.target)
      ) {
        setUserMenu(false)
      }
    }
    document.addEventListener('mousedown', close)
    return () => {
      alive = false
      document.removeEventListener('mousedown', close)
    }
  }, [userMenu])

  // 右键菜单：点别处或滚动就收
  useEffect(() => {
    if (!ctxMenu) return
    const close = () => setCtxMenu(null)
    document.addEventListener('click', close)
    document.addEventListener('scroll', close, true)
    return () => {
      document.removeEventListener('click', close)
      document.removeEventListener('scroll', close, true)
    }
  }, [ctxMenu])

  /** 置顶开关：调完让后端重排一次，顺序以服务端为准。 */
  const toggleTop = async () => {
    if (!ctxMenu) return
    const { scene, peer, top } = ctxMenu
    setCtxMenu(null)
    try {
      await api.setTop(scene, peer, !top)
      setChats(await api.chats())
    } catch (err) {
      setError((err as Error).message)
    }
  }

  const logout = async () => {
    if (loggingOut) return
    setLoggingOut(true)
    setError('')
    try {
      await api.logout()
      setUserMenu(false)
    } catch (err) {
      setError((err as Error).message)
    } finally {
      setLoggingOut(false)
    }
  }

  /** 换号：先退当前登录，再免扫码登上选中的号。 */
  const switchAccount = async (uin: number) => {
    if (loggingOut) return
    setLoggingOut(true)
    setError('')
    try {
      await api.logout()
      // 就算这一步失败也先把菜单收起来：退出已经发出去了，登录页兜底
      setUserMenu(false)
      await api.loginQuick(uin)
    } catch (err) {
      setError((err as Error).message)
    } finally {
      setLoggingOut(false)
    }
  }

  const visible = useMemo(() => {
    const keyword = query.trim().toLowerCase()
    if (tab === 'chats') {
      if (!keyword) return chats
      return chats.filter((item) => item.name.toLowerCase().includes(keyword))
    }
    const list = tab === 'friends' ? contacts.friends : contacts.groups
    if (!keyword) return list
    return list.filter(
      (item) =>
        item.name.toLowerCase().includes(keyword) ||
        (item.remark ?? '').toLowerCase().includes(keyword),
    )
  }, [chats, contacts, query, tab])

  // 单条会话行：正常列表和「群助手」共用同一份渲染，免得两处走样。
  // 免打扰 / 收进群助手的会话有未读时给灰底徽章，照样显示条数，只是不亮红。
  const renderChat = (item: ChatSummary) => (
    <div
      key={`${item.scene}-${item.peer}`}
      className={`chat-row${same(active, item) ? ' active' : ''}${item.is_top ? ' pinned' : ''}`}
      // 给「从好友/群列表点进来」的定位用：按场景+号码能找到这一行
      data-chat={`${item.scene}-${item.peer}`}
      onClick={() => openChat({ scene: item.scene, peer: item.peer })}
      onContextMenu={(event) => {
        event.preventDefault()
        setCtxMenu({
          scene: item.scene,
          peer: item.peer,
          top: item.is_top,
          x: event.clientX,
          y: event.clientY,
        })
      }}
    >
      <Avatar name={item.name} peer={item.peer} group={item.scene === 'group'} />
      <div className="chat-main">
        <div className="chat-line">
          <span className="chat-name">{item.name}</span>
          <span className="chat-time">{timeText(item.last_time)}</span>
        </div>
        <div className="chat-line">
          <span className="chat-preview">{item.last_text || '[消息]'}</span>
          {item.unread > 0 &&
            (item.muted || item.folded ? (
              <span className="badge muted" title="消息免打扰">
                {item.unread}
              </span>
            ) : (
              <span className="badge">{item.unread}</span>
            ))}
        </div>
      </div>
    </div>
  )

  const send = async () => {
    const text = draft.trim()
    if (!text || !active || sending) return
    setSending(true)
    try {
      await api.send(active.scene, active.peer, text)
      setDraft('')
      setError('')
    } catch (err) {
      setError((err as Error).message)
    } finally {
      setSending(false)
    }
  }

  // 选了图片或文件：先传到后端临时目录，拿回来的路径当元素发出去
  const sendFile = async (picked: File | null, kind: 'image' | 'file') => {
    if (!picked || !active || uploading) return
    setUploading(true)
    setError('')
    try {
      const uploaded = await api.upload(picked)
      const elements =
        kind === 'image'
          ? [{ type: 'image', file: uploaded.path, summary: uploaded.name }]
          : [{ type: 'file', name: uploaded.name, url: uploaded.path, size: uploaded.size }]
      await api.sendElements(active.scene, active.peer, elements)
    } catch (err) {
      setError((err as Error).message)
    } finally {
      setUploading(false)
    }
  }

  // 戳一戳：从头像右键菜单进来，user 就是要戳的那个人
  const pokeUser = async (scene: Scene, peer: number, user: number) => {
    if (poking) return
    setPoking(true)
    try {
      await api.poke(scene, peer, user)
      setError('')
    } catch (err) {
      setError((err as Error).message)
    } finally {
      setPoking(false)
    }
  }

  /** 头像菜单里的「戳一戳」：从菜单上取目标，收起菜单再发。 */
  const pokeFromMenu = async () => {
    if (!ctxMenu || ctxMenu.user === undefined) return
    const { scene, peer, user } = ctxMenu
    setCtxMenu(null)
    await pokeUser(scene, peer, user)
  }

  const openContact = (contact: Contact) => {
    // 从好友/群列表点进来的：等会话列表渲染好，把它滚到视野里
    focusRef.current = true
    openChat(contact.id)
    setTab('chats')
    setQuery('')
    // 群助手二级页得收起来，不然列表里根本没有这一行，也就无从定位
    setAssistantOpen(false)
  }

  // 从好友/群列表点进某个会话时，左栏会话列表要跟着滚到那一行 ——
  // 否则会话排在列表下方，看不出自己正打开的是哪一条
  useEffect(() => {
    if (!focusRef.current || tab !== 'chats' || !active) return
    focusRef.current = false
    let cancelled = false

    const locate = () => {
      const box = chatsRef.current
      const row = box?.querySelector<HTMLElement>(`[data-chat="${active.scene}-${active.peer}"]`)
      if (!box || !row) return false
      // 用矩形相减算偏移，只滚这个容器，别用 scrollIntoView 连带滚动祖先
      const boxRect = box.getBoundingClientRect()
      const rowRect = row.getBoundingClientRect()
      const delta = rowRect.top - boxRect.top - (box.clientHeight - rowRect.height) / 2
      box.scrollTo({ top: box.scrollTop + delta, behavior: 'smooth' })
      return true
    }

    // 目标会话可能还在更早的档位里没加载进来：一档一档往内核要，
    // 直到找到它、或者确实要不出更多了（loadMoreChats 返回 false）
    const run = async () => {
      for (let round = 0; round < 30 && !cancelled; round += 1) {
        // 等这一帧渲染完：切页签时列表刚挂上，新一档也是刚 setChats
        await new Promise((resolve) => window.setTimeout(resolve, 0))
        if (cancelled) return
        if (locate()) return
        if (!(await loadMoreRef.current())) return
      }
    }
    void run()

    return () => {
      cancelled = true
    }
  }, [active, tab])

  const title = active ? nameOf(active) : ''
  const subtitle = active
    ? active.scene === 'group'
      ? `群聊 · ${active.peer}`
      : `QQ ${active.peer}`
    : ''
  const selfUin = account?.uin || selfId

  // 菜单内容：桌面是三条杠上方弹出的浮层，窄屏是左侧抽屉，两处共用同一份 JSX
  const menuBody = (
    <>
      {/* 顶上一排小应用：QQNT 菜单的开头就是它们，先占位不接功能 */}
      <div className="rail-menu-apps">
        <button className="rail-menu-app" onClick={() => setUserMenu(false)}>
          <Icon name="star" />
          <span>收藏</span>
        </button>
        <button className="rail-menu-app" onClick={() => setUserMenu(false)}>
          <Icon name="folder" />
          <span>文件</span>
        </button>
      </div>
      <div className="rail-menu-sep" />
      <button className="rail-menu-item" onClick={() => setUserMenu(false)}>
        <Icon name="history" />
        <span>聊天记录管理</span>
      </button>
      <button className="rail-menu-item" onClick={() => setUserMenu(false)}>
        <Icon name="gear" />
        <span>设置</span>
      </button>
      <div className="rail-menu-sep" />
      <div
        className="rail-menu-more"
        // 悬停只认鼠标：触屏上 tap 也会合成 mouseenter，紧接着的 click 会把它抵消，
        // 结果「更多账号」点不开。触屏只走 click 的开关
        onPointerEnter={(event) => {
          if (event.pointerType === 'mouse') setMoreOpen(true)
        }}
        onPointerLeave={(event) => {
          if (event.pointerType === 'mouse') setMoreOpen(false)
        }}
      >
        <button className="rail-menu-item" onClick={() => setMoreOpen((open) => !open)}>
          <Icon name="user" />
          <span>更多账号</span>
          <Icon name="arrow" className="rail-menu-arrow" />
        </button>
        {moreOpen && (
          <div className="rail-submenu">
            {/* 只列不是当前这个号的账号，点谁换谁 */}
            {others
              .filter((item) => item.uin !== selfUin)
              .map((item) => (
                <button
                  key={item.uin}
                  className="rail-menu-item"
                  disabled={loggingOut}
                  onClick={() => void switchAccount(item.uin)}
                >
                  <img
                    className="avatar-img rail-sub-avatar"
                    src={userAvatar(item.uin, 40)}
                    alt=""
                    loading="lazy"
                  />
                  {/* QQ 这里显示的是号码，不是昵称 */}
                  <span>{item.uin}</span>
                </button>
              ))}
            {/* 添加账号就是回到登录页：那里有账号列表和扫码 */}
            <button
              className="rail-menu-item"
              disabled={loggingOut}
              onClick={() => void logout()}
            >
              <Icon name="plus" />
              <span>添加账号</span>
            </button>
          </div>
        )}
      </div>
      <button
        className="rail-menu-item"
        disabled={loggingOut}
        onClick={() => void logout()}
      >
        <Icon name="power" />
        <span>{loggingOut ? '正在退出…' : '退出账号'}</span>
      </button>
    </>
  )

  // 控制台整页替换：它不是弹窗，切过去就不该还留着聊天那一套 DOM
  if (view === 'console') return <ConsolePage onBack={() => setView('chat')} />

  return (
    <div className={`shell${pane === 'chat' ? ' mobile-chat' : ''}`}>
      <nav className="rail">
        <div className="rail-user">
          {/* 头像只做展示：菜单挂在左下角那三条杠上，和 QQNT 一致 */}
          <div className="rail-avatar" title={account ? `${account.nickname}（${account.uin}）` : ''}>
            {selfUin > 0 && !selfBroken ? (
              <img
                className="avatar-img"
                src={userAvatar(selfUin, 140)}
                alt=""
                onError={() => setSelfBroken(true)}
              />
            ) : (
              (account?.nickname || String(selfUin || '?')).slice(0, 1)
            )}
          </div>
        </div>
        <RailButton label="消息" active={tab === 'chats'} onClick={() => setTab('chats')} icon="chat" />
        <RailButton
          label="好友"
          active={tab === 'friends'}
          onClick={() => setTab('friends')}
          icon="user"
        />
        <RailButton label="群聊" active={tab === 'groups'} onClick={() => setTab('groups')} icon="group" />
        <div className="rail-spacer" />
        {/* 控制台：压在三条杠上面，和「更多功能」分开，一眼能找到 */}
        <RailButton
          label="控制台"
          active={false}
          onClick={() => setView('console')}
          icon="terminal"
        />
        {/* 左下角三条杠：QQNT 的主菜单入口，菜单从它上方往右弹 */}
        <div className="rail-menu-wrap" ref={menuRef}>
          <RailButton
            label="更多功能"
            // QQ 的三条杠平时没有底色，只有悬停才有，菜单开着也不点亮
            active={false}
            onClick={() => setUserMenu((open) => !open)}
            icon="menu"
          />
          {userMenu && <div className="rail-menu">{menuBody}</div>}
        </div>
      </nav>

      {/* 窄屏左侧抽屉：桌面竖排导航里的头像与「更多功能」（设置/账号/退出）收进这里，
          底栏只留 消息/好友/群聊/控制台 四个主入口。宽屏下整块被 CSS 藏掉 */}
      {userMenu && (
        <div className="drawer-mask" onClick={() => setUserMenu(false)}>
          <aside className="drawer" ref={drawerRef} onClick={(event) => event.stopPropagation()}>
            <div className="drawer-head">
              <div className="drawer-avatar">
                {selfUin > 0 && !selfBroken ? (
                  <img
                    className="avatar-img"
                    src={userAvatar(selfUin, 140)}
                    alt=""
                    onError={() => setSelfBroken(true)}
                  />
                ) : (
                  (account?.nickname || String(selfUin || '?')).slice(0, 1)
                )}
              </div>
              <div className="drawer-id">
                <div className="drawer-name">{account?.nickname || '未登录'}</div>
                <div className="drawer-uin">{selfUin > 0 ? `QQ ${selfUin}` : ''}</div>
              </div>
            </div>
            <div className="drawer-body">{menuBody}</div>
          </aside>
        </div>
      )}

      <section className="sidebar">
        <div className="sidebar-head">
          {/* 窄屏才有的抽屉入口：桌面竖排导航已经把入口摆在左边了 */}
          <button
            type="button"
            className="icon-btn drawer-btn"
            title="打开菜单"
            aria-label="打开菜单"
            onClick={() => setUserMenu(true)}
          >
            <Icon name="menu" />
          </button>
          <input
            className="search"
            placeholder={tab === 'chats' ? '搜索会话' : '搜索联系人'}
            value={query}
            onChange={(event) => setQuery(event.target.value)}
          />
          {tab !== 'chats' && (
            <button
              className="icon-btn"
              title="刷新联系人"
              onClick={() => {
                api
                  .refreshContacts()
                  .then(setContacts)
                  .catch((err) => setError((err as Error).message))
              }}
            >
              <svg className="rail-icon" viewBox="0 0 24 24" width="18" height="18">
                <path d="M12 5V2L8 6l4 4V7a5 5 0 1 1-5 5H5a7 7 0 1 0 7-7z" />
              </svg>
            </button>
          )}
        </div>

        <div
          className="chat-list"
          ref={chatsRef}
          onScroll={(event) => {
            // 只在「会话」页且没在搜索时要：搜索结果是过滤后的，滚到底不代表
            // 客户端还有更早的会话。留一点余量提前要，滚起来才不卡。
            if (tab !== 'chats' || query.trim() || assistantOpen) return
            const box = event.currentTarget
            if (box.scrollHeight - box.scrollTop - box.clientHeight < 200) {
              void loadMoreChats()
            }
          }}
        >
          {/* 空态要等「确实到了但真的没有」才提示：骨架期 visible 也是空的，
              这时候再说「还没有会话」等于自相矛盾 */}
          {visible.length === 0 && (tab === 'chats' ? chatsReady : contactsReady) && (
            <p className="empty-hint">
              {query.trim()
                ? '没有匹配的会话'
                : tab === 'chats'
                  ? '还没有会话，等一条消息进来'
                  : '这里还没有内容'}
            </p>
          )}
          {tab === 'chats'
            ? (() => {
                const list = visible as ChatSummary[]
                // 首屏还没到货：先按会话行的样子铺一屏骨架，别让左栏空着
                if (!chatsReady && list.length === 0) {
                  return <ChatListSkeleton rows={10} />
                }
                const main = list.filter((item) => !item.folded)
                const folded = list.filter((item) => item.folded)
                // 二级页：客户端点「群助手」是左栏内导航——顶部返回 + 标题，
                // 下面按普通会话的样子列出收纳的群
                if (assistantOpen) {
                  return (
                    <>
                      <div className="assistant-bar">
                        <button
                          className="assistant-back"
                          onClick={() => setAssistantOpen(false)}
                        >
                          <span className="assistant-chevron">‹</span>
                          返回
                        </button>
                        <span className="assistant-title">群助手</span>
                      </div>
                      {folded.length === 0 && (
                        <p className="empty-hint">暂时没有收进群助手的群</p>
                      )}
                      {folded.map(renderChat)}
                    </>
                  )
                }
                // 主列表：「群助手」本身就是一条会话——时间取收纳群里最新的
                // 一条，副标题是有新消息的群数，按时间插进排序位置
                const newest = folded.reduce((acc, item) => Math.max(acc, item.last_time), 0)
                const fresh = folded.filter((item) => item.unread > 0).length
                const entry = folded.length > 0 && (
                  <div
                    key="assistant-entry"
                    className="chat-row"
                    onClick={() => setAssistantOpen(true)}
                  >
                    <AssistantIcon />
                    <div className="chat-main">
                      <div className="chat-line">
                        <span className="chat-name">群助手</span>
                        <span className="chat-time">{timeText(newest)}</span>
                      </div>
                      <div className="chat-line">
                        <span className="chat-preview">
                          {fresh > 0 ? `${fresh} 个群聊有新消息` : '暂无新消息'}
                        </span>
                      </div>
                    </div>
                  </div>
                )
                const rows: JSX.Element[] = []
                let placed = false
                for (const item of main) {
                  // 置顶会话永远压在最上面，「群助手」只在非置顶区里按时间找位置，
                  // 否则会被插到几条置顶会话中间
                  if (entry && !placed && !item.is_top && item.last_time <= newest) {
                    rows.push(entry)
                    placed = true
                  }
                  rows.push(renderChat(item))
                }
                if (entry && !placed) rows.push(entry)
                return (
                  <>
                    {rows}
                    {/* 滚到底要更多会话：先垫一条会话骨架，位置和真行一致 */}
                    {loadingMoreChats && <ChatRowSkeleton />}
                    {!loadingMoreChats && noMoreChats && list.length > 0 && (
                      <p className="messages-more">没有更多会话了</p>
                    )}
                  </>
                )
              })()
            : !contactsReady && (visible as Contact[]).length === 0
              ? <ContactListSkeleton rows={10} />
              : (visible as Contact[]).map((item) => (
                <div
                  key={`${item.id.scene}-${item.id.peer}`}
                  className={`chat-row${same(active, item.id) ? ' active' : ''}`}
                  onClick={() => openContact(item)}
                >
                  <Avatar
                    name={item.remark?.trim() || item.name}
                    peer={item.id.peer}
                    group={item.id.scene === 'group'}
                  />
                  <div className="chat-main">
                    <div className="chat-line">
                      <span className="chat-name">{item.remark?.trim() || item.name}</span>
                    </div>
                    <div className="chat-line">
                      <span className="chat-preview">{item.id.peer}</span>
                    </div>
                  </div>
                </div>
              ))}
        </div>
      </section>

      <section className="chat-pane">
        {active ? (
          <>
            <header className="chat-head">
              {/* 窄屏单栏时的返回键：回到会话列表。宽屏三栏同屏，这个按钮被 CSS 藏起来 */}
              <button
                type="button"
                className="chat-back"
                title="返回会话列表"
                aria-label="返回会话列表"
                onClick={() => setPane('list')}
              >
                <svg
                  viewBox="0 0 24 24"
                  width="20"
                  height="20"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  aria-hidden="true"
                >
                  <path d="M15 5 8 12l7 7" />
                </svg>
              </button>
              <div className="chat-head-main">
                <div className="chat-head-title">{title}</div>
                <div className="chat-head-sub">{subtitle}</div>
              </div>
              <div className="chat-head-spacer" />
            </header>

            <div
              className="messages"
              ref={listRef}
              onScroll={(event) => {
                // 快滚到顶就去拉更早的一批
                if (event.currentTarget.scrollTop < 40) void loadEarlier()
              }}
            >
              {/* 往上翻更早的消息：顶部先垫两条消息骨架，位置和真消息一致 */}
              {loadingMore && <EarlierSkeleton />}
              {/* 会话刚打开、历史还没回来：按消息的样子铺一段骨架 */}
              {!timelineReady && timeline.length === 0 && <TimelineSkeleton />}
              {!loadingMore && noMore && timeline.length > 0 && (
                <div className="messages-more">没有更早的消息了</div>
              )}
              {timeline.map((entry, index) => {
                if (entry.kind === 'notice') {
                  return (
                    <div className="notice" key={`notice-${index}`}>
                      {entry.text}
                    </div>
                  )
                }
                const message = entry.data
                // 系统提示（撤回、入群、拍一拍…）：客户端里是一条居中灰字，
                // 不是谁说的话，所以不带头像、气泡，也不打断时间分隔
                const only = message.elements.length === 1 ? message.elements[0] : null
                if (only && only.type === 'tip') {
                  return (
                    <div className="notice" key={message.id}>
                      {tipText(only.text, selfId, nameOfUin)}
                    </div>
                  )
                }
                const previous = timeline[index - 1]
                const gap =
                  !previous ||
                  previous.kind !== 'message' ||
                  message.time - previous.data.time > 300
                return (
                  <div key={message.id}>
                    {gap && message.time > 0 && (
                      <div className="time-divider">{timeText(message.time)}</div>
                    )}
                    <div className={`msg${message.outgoing ? ' self' : ''}`}>
                      {/* 气泡边上永远是「发消息这个人」的头像：群里也一样，用的是
                          成员自己的号码。群头像是另一套接口（群号在路径里），
                          拿成员号码去查只会查到一张不相干的图。
                          右键头像 = 戳一戳（对齐 QQNT）；自己发的消息不用戳。 */}
                      <div
                        onContextMenu={(event) => {
                          if (message.outgoing || !active) return
                          event.preventDefault()
                          setCtxMenu({
                            scene: active.scene,
                            peer: active.peer,
                            user: message.sender,
                            x: event.clientX,
                            y: event.clientY,
                          })
                        }}
                      >
                        <Avatar
                          name={message.nickname || String(message.sender)}
                          peer={message.sender}
                          group={false}
                        />
                      </div>
                      <div className="msg-body">
                        {!message.outgoing && active.scene === 'group' && (
                          <span className="msg-name">{message.nickname || message.sender}</span>
                        )}
                        <div className="bubble">
                          {message.elements.length > 0
                            ? message.elements.map((element, position) => (
                                <span key={position}>{renderElement(element)}</span>
                              ))
                            : message.text}
                        </div>
                      </div>
                    </div>
                  </div>
                )
              })}
              <div ref={bottomRef} />
            </div>

            <div className="composer">
              <div className="composer-tools">
                <button
                  type="button"
                  className="tool-btn"
                  title="表情"
                  aria-label="表情"
                  onClick={() => setEmojiOpen((open) => !open)}
                >
                  <Smile size={17} strokeWidth={1.7} />
                </button>
                <button
                  type="button"
                  className="tool-btn"
                  title="发送图片"
                  aria-label="发送图片"
                  disabled={!active || uploading}
                  onClick={() => imageInputRef.current?.click()}
                >
                  <ImagePlus size={17} strokeWidth={1.7} />
                </button>
                <button
                  type="button"
                  className="tool-btn"
                  title="发送文件"
                  aria-label="发送文件"
                  disabled={!active || uploading}
                  onClick={() => fileInputRef.current?.click()}
                >
                  <Paperclip size={17} strokeWidth={1.7} />
                </button>
                {uploading && <span className="hint">上传中…</span>}
                <span className="hint">{error}</span>
              </div>
              {emojiOpen && (
                <div className="emoji-panel">
                  {EMOJIS.map((emoji) => (
                    <button
                      type="button"
                      className="emoji-cell"
                      key={emoji}
                      onClick={() => {
                        setDraft((prev) => prev + emoji)
                        setEmojiOpen(false)
                      }}
                    >
                      {emoji}
                    </button>
                  ))}
                </div>
              )}
              <textarea
                className="composer-input"
                placeholder={`发消息给 ${title}`}
                value={draft}
                onChange={(event) => setDraft(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === 'Enter' && !event.shiftKey) {
                    event.preventDefault()
                    void send()
                  }
                }}
              />
              <div className="composer-foot">
                <span className="hint">Enter 发送 · Shift+Enter 换行</span>
                <button className="send-btn" onClick={() => void send()} disabled={!draft.trim() || sending}>
                  发送
                </button>
              </div>
              {/* 选中的文件先传到后端，再当消息元素发出去 */}
              <input
                ref={imageInputRef}
                type="file"
                accept="image/*"
                style={{ display: 'none' }}
                onChange={(event) => {
                  const picked = event.target.files?.[0] ?? null
                  event.target.value = ''
                  void sendFile(picked, 'image')
                }}
              />
              <input
                ref={fileInputRef}
                type="file"
                style={{ display: 'none' }}
                onChange={(event) => {
                  const picked = event.target.files?.[0] ?? null
                  event.target.value = ''
                  void sendFile(picked, 'file')
                }}
              />
            </div>
          </>
        ) : (
          <div className="placeholder">
            {error ? error : '从左边选一个会话开始聊天'}
          </div>
        )}
      </section>

      {/* 右键菜单：消息头像上是「戳一戳」，会话行上是置顶开关 */}
      {ctxMenu && (
        <div className="ctx-menu" style={{ left: ctxMenu.x, top: ctxMenu.y }}>
          {ctxMenu.user !== undefined ? (
            <button className="ctx-item" disabled={poking} onClick={() => void pokeFromMenu()}>
              戳一戳
            </button>
          ) : (
            <button className="ctx-item" onClick={() => void toggleTop()}>
              {ctxMenu.top ? '取消置顶' : '置顶'}
            </button>
          )}
        </div>
      )}
    </div>
  )
}

/* ---------------- 小组件 ---------------- */

function RailButton(props: {
  label: string
  active: boolean
  onClick: () => void
  icon: IconName
}) {
  return (
    <button
      className={`rail-btn${props.active ? ' active' : ''}`}
      title={props.label}
      onClick={props.onClick}
    >
      <Icon name={props.icon} />
      {/* 文字标签只在窄屏的底部 tab 栏显示：桌面竖排导航是 72px 宽的图标栏 */}
      <span className="rail-label">{props.label}</span>
    </button>
  )
}

/** 菜单和侧栏里用到的全部图标名。 */
type IconName =
  | 'chat'
  | 'user'
  | 'group'
  | 'gear'
  | 'menu'
  | 'star'
  | 'folder'
  | 'history'
  | 'arrow'
  | 'plus'
  | 'power'
  | 'terminal'

function Icon({ name, className }: { name: IconName; className?: string }) {
  // 每条都是单个 path 的 d：多段子路径靠 evenodd 挖孔（圆环、齿轮内孔）
  const paths: Record<IconName, string> = {
    chat: 'M4 3h16a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H9l-5 4v-4H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z',
    user: 'M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zm0 2c-4 0-8 2-8 5v1h16v-1c0-3-4-5-8-5z',
    group: 'M8 11a3 3 0 1 0 0-6 3 3 0 0 0 0 6zm8 0a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM8 13c-3 0-6 1.6-6 4v1h12v-1c0-2.4-3-4-6-4zm8 0c-.9 0-1.8.1-2.6.4 1.6 1 2.6 2.3 2.6 3.6v1h6v-1c0-2.4-3-4-6-4z',
    gear: 'M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8zm9 4a9 9 0 0 0-.2-1.8l2-1.5-2-3.4-2.3 1a9 9 0 0 0-3.1-1.8L15 2H9l-.4 2.5a9 9 0 0 0-3.1 1.8l-2.3-1-2 3.4 2 1.5a9 9 0 0 0 0 3.6l-2 1.5 2 3.4 2.3-1a9 9 0 0 0 3.1 1.8L9 22h6l.4-2.5a9 9 0 0 0 3.1-1.8l2.3 1 2-3.4-2-1.5c.1-.6.2-1.2.2-1.8z',
    menu: 'M4 6.6h16v1.8H4zM4 11.1h16v1.8H4zM4 15.6h16v1.8H4z',
    star: 'M12 2.5l2.9 5.9 6.5 1-4.7 4.6 1.1 6.5-5.8-3-5.8 3 1.1-6.5L2.6 9.4l6.5-1z',
    folder: 'M3 5.5A1.5 1.5 0 0 1 4.5 4h4.6l2 2h8.4A1.5 1.5 0 0 1 21 7.5v11a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 18.5z',
    history: 'M12 3a9 9 0 1 1-9 9 9 9 0 0 1 9-9zm0 2a7 7 0 1 0 7 7 7 7 0 0 0-7-7zm-1 2h2v5h4v2h-6z',
    arrow: 'M10 5l7 7-7 7-1.4-1.4L14.2 12 8.6 6.4z',
    plus: 'M11 5h2v6h6v2h-6v6h-2v-6H5v-2h6z',
    power: 'M11 2.8h2V11h-2zM7.2 5.5l1.3 1.5a5.5 5.5 0 1 0 7 0l1.3-1.5a7.5 7.5 0 1 1-9.6 0z',
    // 控制台：一个终端窗口，里面是提示符箭头和一道下划线，靠 evenodd 挖成孔
    terminal:
      'M4 3h16a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zm4.7 5.3a1 1 0 0 0 0 1.4L10.6 12l-2.9 2.3a1 1 0 1 0 1.4 1.4l3.6-3a1 1 0 0 0 0-1.4l-3.6-3a1 1 0 0 0-1.4 0zM13 16a1 1 0 1 0 0 2h4a1 1 0 1 0 0-2z',
  }
  return (
    <svg className={className ?? 'rail-icon'} viewBox="0 0 24 24">
      <path d={paths[name]} fillRule="evenodd" />
    </svg>
  )
}

/**
 * 「群助手」头像：黄底圆角方块 + 两个叠起来的白色对话气泡（表示「一堆群聊」）。
 * 全部是矢量路径，不含任何 emoji 字符；尺寸和普通会话头像一致。
 */
function AssistantIcon() {
  return (
    <svg className="assistant-avatar" viewBox="0 0 40 40" aria-hidden="true">
      <defs>
        <linearGradient id="assistant-avatar-bg" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stopColor="#ffb02e" />
          <stop offset="100%" stopColor="#f5900c" />
        </linearGradient>
      </defs>
      {/* 底板：客户端是圆角方形，不是圆形 */}
      <rect width="40" height="40" rx="10" fill="url(#assistant-avatar-bg)" />
      {/* 后面那个气泡：半透明白，露出一角，做出「不止一个群」的层次 */}
      <rect x="15" y="7" width="20" height="14" rx="4" fill="#ffffff" fillOpacity="0.45" />
      {/* 前面那个气泡：纯白 */}
      <rect x="7" y="14" width="18" height="14" rx="4" fill="#ffffff" />
      {/* 前气泡里的两条「文字」线，用底色挖出来 */}
      <path d="M11 18h10v2H11zM11 22h6v2h-6z" fill="#f5900c" />
    </svg>
  )
}

/**
 * 头像：有号码就去腾讯那取真头像，取不到（无号 / 两次都失败）退回色块首字。
 *
 * 群头像是另一套接口，且只有 p.qlogo.cn 一个域名，所以群头像失败直接退色块。
 */
function Avatar({ name, peer, group }: { name: string; peer?: number; group: boolean }) {
  // 0 = 主接口，1 = 备用接口，2 = 认输，用色块
  const [stage, setStage] = useState(0)
  // 图到了没有：没到之前铺骨架流光，到了再淡入
  const [ready, setReady] = useState(false)
  const imgRef = useRef<HTMLImageElement | null>(null)
  // 换人换会话时重来一遍，别把上一个人的失败记在新头像头上
  useEffect(() => {
    setStage(0)
    // 命中浏览器缓存的图可能在 effect 之前就已经 load 完（load 事件比
    // effect 早），这时若一律置 false，骨架就会永远挂着；先问一句 complete
    const img = imgRef.current
    setReady(Boolean(img && img.complete && img.naturalWidth > 0))
  }, [peer, group])

  const hue = useMemo(() => {
    let hash = 0
    for (const char of name) hash = (hash * 31 + char.charCodeAt(0)) % 360
    return hash
  }, [name])

  const number = peer ?? 0
  const source =
    number <= 0 || stage > 1
      ? ''
      : group
        ? groupAvatar(number)
        : stage === 0
          ? userAvatar(number)
          : userAvatarFallback(number)

  // 换源（主接口失败换备用）时同理：已经缓存过的直接算到了
  useEffect(() => {
    const img = imgRef.current
    if (img && img.complete && img.naturalWidth > 0) setReady(true)
  }, [source])

  return (
    <div
      className={`avatar${group ? ' group' : ''}${source && !ready ? ' loading' : ''}`}
      // 有图就不铺底色，图没加载出来之前也靠底色兜着
      style={source ? undefined : { background: `hsl(${hue} 55% 58%)` }}
      title={name}
    >
      {source ? (
        <img
          ref={imgRef}
          className={`avatar-img${ready ? ' ready' : ''}`}
          src={source}
          alt=""
          loading="lazy"
          // 解码放到别的线程，别跟列表滚动抢主线程
          decoding="async"
          onLoad={() => setReady(true)}
          onError={() => {
            // 换下一个源，骨架重新铺上
            setReady(false)
            setStage((current) => (group ? 2 : current + 1))
          }}
        />
      ) : (
        name.slice(0, 1).toUpperCase()
      )}
    </div>
  )
}

/* ---------------- 消息元素 ---------------- */

function renderElement(element: Element) {
  switch (element.type) {
    case 'text':
      return element.text
    case 'at':
      return <span className="tag">@{element.name || element.uin}</span>
    case 'mention_all':
      return <span className="tag">@全体成员</span>
    case 'face':
      return <span className="tag">[表情]</span>
    case 'image':
      return element.url ? (
        <img src={element.url} alt={element.summary ?? '图片'} loading="lazy" />
      ) : (
        <span className="tag">{element.summary ?? '[图片]'}</span>
      )
    case 'voice':
      return <span className="tag">[语音{element.duration ? ` ${element.duration}"` : ''}]</span>
    case 'video':
      return <span className="tag">{element.summary ?? '[视频]'}</span>
    case 'file':
      return (
        <span className="tag">
          [文件] {element.name}
          {element.size ? ` (${sizeText(element.size)})` : ''}
        </span>
      )
    case 'reply':
      return null
    case 'json':
    case 'xml':
      return <span className="tag">[卡片]</span>
    case 'poke':
      return <span className="tag">[戳一戳]</span>
    case 'dice':
      return <span className="tag">[骰子]</span>
    case 'rps':
      return <span className="tag">[猜拳]</span>
    case 'mface':
      return <span className="tag">{element.summary ?? '[表情包]'}</span>
    case 'markdown':
      return element.content
    case 'music':
      return <span className="tag">[音乐] {element.title ?? ''}</span>
    case 'contact':
      return <span className="tag">{element.kind === 'group' ? '[推荐群]' : '[推荐好友]'}</span>
    case 'location':
      return <span className="tag">[位置] {element.title}</span>
    case 'share':
      return <span className="tag">[链接] {element.title}</span>
    case 'forward':
      return <span className="tag">[合并转发]</span>
    case 'anonymous':
      return null
    default:
      return null
  }
}

/**
 * 灰条里的号码占位换成昵称。
 *
 * 戳一戳（拍一拍）的灰条原文里双方写的是号码：前端有联系人表，换成昵称、
 * 自己换成「你」，历史里那条灰条就和实时通知显示得一样。认不出来的号码
 * 保持原样——宁可留着号码，也别把话吃没了。
 */
function tipText(
  text: string,
  selfId: number,
  name: (uin: number | undefined) => string,
): string {
  return text.replace(/(?<!\d)\d{5,}(?!\d)/g, (digits) => {
    const uin = Number(digits)
    if (uin === selfId) return '你'
    const label = name(uin)
    return label && label !== digits ? label : digits
  })
}

function noticeText(
  notice: NoticeData,
  name: (uin: number | undefined) => string,
  selfId: number,
): string {
  // 自己发起的事客户端灰条里显示「你」，这里保持一致
  const user = notice.user ? (notice.user === selfId ? '你' : name(notice.user)) : ''
  const operator = notice.operator ? name(notice.operator) : user
  switch (notice.kind) {
    case 'group_increase':
      return `${user} 加入了群聊`
    case 'group_decrease':
      return `${user} 离开了群聊`
    case 'group_admin':
      return notice.set ? `${user} 被设为管理员` : `${user} 被取消了管理员`
    case 'group_ban':
      return notice.duration ? `${user} 被禁言 ${notice.duration} 秒` : `${user} 被解除禁言`
    case 'group_recall':
      return `${operator} 撤回了一条消息`
    case 'friend_recall':
      return '对方撤回了一条消息'
    case 'poke': {
      // 文案用后端带来的灰条原文（号码占位）：把号码换成昵称、自己换成「你」，
      // 展示效果就和客户端一致；原文里只有动作词没有号码时，把发起人补在前头
      const raw = notice.text?.trim()
      if (raw) {
        const label = (uin: number | undefined) => (uin ? (uin === selfId ? '你' : name(uin)) : '')
        // 只替换独立成段的号码：前后都不是数字，免得误伤昵称里的数字
        const swap = (text: string, uin: number, to: string) =>
          text.replace(new RegExp(`(?<!\\d)${uin}(?!\\d)`, 'g'), to)
        let out = notice.user ? swap(raw, notice.user, label(notice.user)) : raw
        if (notice.target && notice.target !== notice.user) {
          out = swap(out, notice.target, label(notice.target))
        }
        // 原文里没带号码（灰条只给了动作词）时补上发起人，别让人看不出是谁戳的
        if (notice.user && !/\d/.test(raw)) out = `${label(notice.user)} ${out}`
        return out
      }
      // 后端确实没给原文（旧进程或模板缺字段）才退到这一句，只说清「谁戳了谁」
      const target = notice.target ? (notice.target === selfId ? '你' : name(notice.target)) : ''
      if (!target) return `${user} 戳了戳你`
      if (notice.user && notice.user === notice.target) return `${user} 戳了戳自己`
      return `${user} 戳了戳 ${target}`
    }
    case 'friend_add':
      return `${user} 成了你的新好友`
    case 'offline_file':
      return `收到离线文件 ${notice.file?.name ?? ''}`
    default:
      return notice.kind
  }
}

/* ---------------- 格式化 ---------------- */

/**
 * 时间戳格式化。后端有的字段是毫秒（消息 time、会话 last_time），
 * 有的是秒（灰条通知），这里按数量级自动判：小于 1e12 当秒算。
 */
function timeText(stamp: number): string {
  if (!stamp) return ''
  const date = new Date(stamp < 1e12 ? stamp * 1000 : stamp)
  const now = new Date()
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate()
  const hh = String(date.getHours()).padStart(2, '0')
  const mm = String(date.getMinutes()).padStart(2, '0')
  if (sameDay) return `${hh}:${mm}`
  const month = String(date.getMonth() + 1).padStart(2, '0')
  const day = String(date.getDate()).padStart(2, '0')
  return `${month}-${day} ${hh}:${mm}`
}

function sizeText(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`
}
