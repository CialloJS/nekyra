/**
 * 骨架屏：接口慢的时候先把「马上要出现的结构」画出来，别让用户对着空白等。
 *
 * 每个骨架都照着真实 DOM 摆（复用 .chat-row / .chat-main / .msg / .msg-body
 * 这些真类名），所以数据一到、换成真内容时不会跳位置。
 */

/** 一条会话行骨架：头像 + 两行条，和 .chat-row 完全同构 */
export function ChatRowSkeleton() {
  return (
    <div className="chat-row skeleton">
      <span className="skel skel-avatar" />
      <div className="chat-main">
        <div className="chat-line">
          <span className="skel skel-name" />
          <span className="skel skel-time" />
        </div>
        <div className="chat-line">
          <span className="skel skel-preview" />
        </div>
      </div>
    </div>
  )
}

/** 会话列表首屏：铺几条会话行，撑住左栏的高度 */
export function ChatListSkeleton({ rows = 8 }: { rows?: number }) {
  return (
    <>
      {Array.from({ length: rows }, (_, index) => (
        <ChatRowSkeleton key={index} />
      ))}
    </>
  )
}

/** 好友 / 群列表骨架：同一套行结构，只是没有右侧时间 */
export function ContactListSkeleton({ rows = 8 }: { rows?: number }) {
  return (
    <>
      {Array.from({ length: rows }, (_, index) => (
        <div className="chat-row skeleton" key={index}>
          <span className="skel skel-avatar" />
          <div className="chat-main">
            <div className="chat-line">
              <span className="skel skel-name" />
            </div>
            <div className="chat-line">
              <span className="skel skel-uid" />
            </div>
          </div>
        </div>
      ))}
    </>
  )
}

/** 一条消息骨架：头像 + 气泡；自己发的靠右 */
export function MessageSkeleton({ self = false, width = '60%' }: { self?: boolean; width?: string }) {
  return (
    <div className={`msg skeleton${self ? ' self' : ''}`}>
      <span className="skel skel-avatar" />
      <div className="msg-body">
        <span className="skel skel-bubble" style={{ width }} />
      </div>
    </div>
  )
}

/** 聊天区首屏：长短错落的几条，看起来就像一段真实对话 */
export function TimelineSkeleton() {
  const rows = [
    { self: false, width: '46%' },
    { self: true, width: '32%' },
    { self: false, width: '64%' },
    { self: false, width: '38%' },
    { self: true, width: '52%' },
    { self: false, width: '28%' },
  ]
  return (
    <>
      {rows.map((row, index) => (
        <MessageSkeleton key={index} self={row.self} width={row.width} />
      ))}
    </>
  )
}

/** 往上翻更早的消息：顶部先垫两条，位置和真消息一致 */
export function EarlierSkeleton() {
  return (
    <>
      <MessageSkeleton width="44%" />
      <MessageSkeleton width="58%" />
    </>
  )
}
