// 顶层三态：没口令给口令门禁页，登录了给主界面，其余给 QQ 登录页。
//
// 登录态由事件流推着走：后端一旦说 `online` 就切主界面，说 `offline` 就退回
// 登录页，不用前端轮询。口令则是进门前的一次性判断，过了就不再管。

import { useEffect, useState } from 'react'
import { UnauthorizedError, api, clearToken, connect, live, token } from './api'
import LoginPage from './LoginPage'
import MainPage from './MainPage'
import TokenPage from './TokenPage'
import type { Session } from './types'

export default function App() {
  const [session, setSession] = useState<Session | null>(null)
  // 本地没口令就直接进门禁页：口令没过之前不该去连事件流，
  // 也不该先闪一下 QQ 登录页再跳走
  const [locked, setLocked] = useState(() => token() === '')
  const [ready, setReady] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  // 先问一次当前状态：刷新页面后能直接回到该在的地方
  useEffect(() => {
    if (locked) return
    let alive = true
    api
      .session()
      .then((current) => {
        if (alive) setSession(current)
      })
      .catch((err) => {
        if (!alive) return
        // 口令失效（改过配置、清过缓存）：退回门禁页重新输入，
        // 而不是在登录页上挂一条看不懂的报错
        if (err instanceof UnauthorizedError) {
          setLocked(true)
          return
        }
        setError((err as Error).message)
      })
      .finally(() => {
        if (alive) setReady(true)
      })
    return () => {
      alive = false
    }
  }, [locked])

  // 事件流：登录态自己消化，其余原样转给当前页面
  useEffect(() => {
    if (locked) return
    return connect((event) => {
      if (event.type === 'login') {
        const login = event.data
        setSession((prev) => ({
          login,
          self_id: login.account?.uin ?? prev?.self_id ?? 0,
        }))
        return
      }
      live.emit(event)
    })
  }, [locked])

  const refresh = async () => {
    setBusy(true)
    setError('')
    try {
      await api.refreshQr()
    } catch (err) {
      setError((err as Error).message)
    } finally {
      setBusy(false)
    }
  }

  // 口令页最优先：没过门就什么都不渲染，避免登录页/主界面的请求白白撞 401
  if (locked) {
    return (
      <TokenPage
        onPass={() => {
          // 重新走一遍「问状态」：ready 归零，避免闪一下上一轮的界面
          setReady(false)
          setError('')
          setLocked(false)
        }}
      />
    )
  }

  if (!ready) {
    return <div className="placeholder">正在连接后端…</div>
  }

  // 没有会话快照时按未登录处理，别让页面白屏
  const login = session?.login ?? {
    phase: 'offline' as const,
    qrcode: null,
    expire_at: 0,
    account: null,
    message: error || '连不上后端，请确认服务已启动',
  }

  if (login.phase !== 'online') {
    return (
      <LoginPage
        login={login}
        busy={busy}
        error={error}
        onRefresh={refresh}
        onLock={() => {
          // 退回口令页：本地口令一并清掉，下次进来要重新输入
          clearToken()
          setReady(false)
          setError('')
          setLocked(true)
        }}
      />
    )
  }

  return <MainPage selfId={session?.self_id ?? 0} account={login.account} />
}
