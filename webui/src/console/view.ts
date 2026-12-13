// 「聊天 / 控制台」这一层视图状态：记住上次停在哪一屏。
//
// 两处一起记：地址栏 hash（能刷新、能收藏、能前进后退）+ localStorage（hash 丢了也还在）。
// hash 形状：
//   #chat            聊天
//   #console         控制台（默认页）
//   #console/logs    控制台的某个标签页

import { useCallback, useEffect, useState } from 'react'

export type AppView = 'chat' | 'console'

const VIEW_KEY = 'nekyra-view'
const TAB_KEY = 'nekyra-console-tab'

/** 去掉 `#` 与可选的 `/`，拿到 `console/logs` 这种裸串。 */
function bareHash(): string {
  return window.location.hash.replace(/^#\/?/, '')
}

function hashView(): AppView | null {
  const raw = bareHash()
  if (raw === 'chat') return 'chat'
  if (raw === 'console' || raw.startsWith('console/')) return 'console'
  return null
}

function hashTab(): string | null {
  const raw = bareHash()
  if (!raw.startsWith('console/')) return null
  const rest = raw.slice('console/'.length).split('/')[0]
  return rest || null
}

function storedView(): AppView | null {
  const raw = localStorage.getItem(VIEW_KEY)
  return raw === 'chat' || raw === 'console' ? raw : null
}

/** 控制台上次停在哪个标签页：给「从聊天切回控制台」时补 hash 用。 */
export function storedTab(): string | null {
  return localStorage.getItem(TAB_KEY)
}

/**
 * 当前视图。初值优先看地址栏，其次看本地记的，最后才默认聊天。
 *
 * 返回的 setter 会同步写 localStorage 与 hash：`pushState` 而不是替换，
 * 这样浏览器后退能从控制台回到聊天。
 */
export function useAppView(): readonly [AppView, (next: AppView) => void] {
  const [view, setView] = useState<AppView>(() => hashView() ?? storedView() ?? 'chat')

  const change = useCallback((next: AppView) => {
    setView(next)
    localStorage.setItem(VIEW_KEY, next)
    const hash = next === 'console' ? `#console/${storedTab() ?? 'overview'}` : '#chat'
    if (window.location.hash !== hash) window.history.pushState({}, '', hash)
  }, [])

  // 后退 / 前进 / 手改地址栏：跟着 hash 走
  useEffect(() => {
    const sync = () => {
      const next = hashView()
      if (!next) return
      setView(next)
      localStorage.setItem(VIEW_KEY, next)
    }
    window.addEventListener('popstate', sync)
    window.addEventListener('hashchange', sync)
    return () => {
      window.removeEventListener('popstate', sync)
      window.removeEventListener('hashchange', sync)
    }
  }, [])

  return [view, change] as const
}

/**
 * 控制台内部的标签页。初值同样先看 hash，再看本地记录，不在名单里就退回第一个。
 *
 * 切页用 `replaceState`：标签页之间的切换不值得在历史里堆一长串。
 */
export function useConsoleTab(keys: readonly string[]): readonly [string, (next: string) => void] {
  const [tab, setTab] = useState<string>(() => {
    const found = hashTab() ?? storedTab()
    return found && keys.includes(found) ? found : keys[0]
  })

  const change = useCallback((next: string) => {
    setTab(next)
    localStorage.setItem(TAB_KEY, next)
    window.history.replaceState({}, '', `#console/${next}`)
  }, [])

  // 首次挂载把 hash 补全：`#console` 这种裸的也要落到具体某一页，
  // 否则刷新回来还得再猜一次
  useEffect(() => {
    window.history.replaceState({}, '', `#console/${tab}`)
  }, [tab])

  return [tab, change] as const
}
