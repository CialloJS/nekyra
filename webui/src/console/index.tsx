// 控制台外壳。
//
// 和聊天界面同一个产品：同样的 QQNT 令牌、同样的品牌蓝、同样的圆角与字号阶梯。
// 左侧导航（图标 + 文字）可折叠成一条纯图标栏；顶部是品牌位（N 字标 + NEKYRA），
// 右侧顶栏只写「这是哪一页」。账号只在总览的主视觉区出现一次 —— 不在两处重复同一件事。
// 不做光轨、不做发光、不做自定义配色 —— 那些是装饰，不是信息。

import {
  ArrowLeft,
  LayoutDashboard,
  Network,
  PanelLeftClose,
  PanelLeftOpen,
  ScrollText,
  Settings2,
  Terminal,
  type LucideIcon,
} from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { api } from '../api'
import type { ConsoleOverview } from '../types'
import Debug from './Debug'
import Logs from './Logs'
import Nodes from './Nodes'
import Overview from './Overview'
import Settings from './Settings'
import { ToastProvider, ToastViewport, TooltipProvider, cn } from './ui'
import { useConsoleTab } from './view'
import './theme.css'

interface Tab {
  key: string
  label: string
  desc: string
  icon: LucideIcon
}

const TABS: Tab[] = [
  { key: 'overview', label: '总览', desc: '运行状态与计数', icon: LayoutDashboard },
  { key: 'nodes', label: '节点配置', desc: 'QQNT 与 OneBot 端点', icon: Network },
  { key: 'logs', label: '日志', desc: '实时事件流', icon: ScrollText },
  { key: 'settings', label: '系统设置', desc: '当前生效的配置', icon: Settings2 },
  { key: 'debug', label: '调试', desc: '手动触发与排查', icon: Terminal },
]

const KEYS = TABS.map((item) => item.key)

/** 折叠状态记在这儿：切回聊天再进来，还是上次那个样子。 */
const RAIL_KEY = 'nekyra-console-rail'

export default function ConsolePage({ onBack }: { onBack: () => void }) {
  const [tab, setTab] = useConsoleTab(KEYS)
  const [overview, setOverview] = useState<ConsoleOverview | null>(null)
  const [error, setError] = useState('')
  const [collapsed, setCollapsed] = useState(() => window.localStorage.getItem(RAIL_KEY) === '1')

  useEffect(() => {
    window.localStorage.setItem(RAIL_KEY, collapsed ? '1' : '0')
  }, [collapsed])

  // 总览数据提在外壳层：顶栏和总览页共用一份，不用各拉一遍
  useEffect(() => {
    let alive = true
    const load = () => {
      api
        .consoleOverview()
        .then((value) => {
          if (!alive) return
          setOverview(value)
          setError('')
        })
        .catch((err) => {
          if (alive) setError((err as Error).message)
        })
    }
    void load()
    // 总览看的是「此刻」：五秒一刷，省得手动点
    const timer = window.setInterval(load, 5000)
    return () => {
      alive = false
      window.clearInterval(timer)
    }
  }, [])

  const active = useMemo(() => TABS.find((item) => item.key === tab) ?? TABS[0], [tab])

  return (
    <ToastProvider>
      <TooltipProvider delayDuration={400}>
        {/* 根容器的底色/文字/字体全部用工具类表达，不再有手写 CSS 层 */}
        <div className="flex h-dvh overflow-hidden bg-surface-0 font-sans text-body text-ink-1 antialiased">
          {/* ---------------- 左侧导航（可折叠） ---------------- */}
          <aside
            className={cn(
              'flex shrink-0 flex-col border-r border-line bg-rail',
              // 折叠只动宽度，图标位置跟着居中，不做位移动画
              'transition-[width] duration-150 ease-out',
              // 窄屏（<640px）固定成纯图标栏：手机屏幕放不下 264px 的侧栏
              collapsed ? 'w-14' : 'w-14 sm:w-rail',
            )}
          >
            {/* 左上角是品牌位，不是身份位：账号只在总览的主视觉区出现一次。
                折叠时只留「N」字标 —— 品牌在，账号不重复。 */}
            <div
              className={cn(
                'flex items-center gap-2.5 py-3.5',
                collapsed ? 'justify-center px-2' : 'px-3.5',
              )}
            >
              <span
                aria-hidden
                className="grid size-7 shrink-0 place-items-center rounded-[6px] bg-brand-soft text-meta font-semibold text-brand"
              >
                N
              </span>
              {collapsed ? null : (
                <span className="hidden truncate text-body font-semibold tracking-[0.18em] text-ink-1 sm:inline">
                  NEKYRA
                </span>
              )}
            </div>

            {/* 导航平铺五项，行高 44px：只把体量调大，不加分组、不加内容。 */}
            <nav className="flex flex-1 flex-col gap-1 overflow-y-auto px-2 py-3">
              {TABS.map((item) => {
                const Glyph = item.icon
                const selected = tab === item.key
                return (
                  <button
                    key={item.key}
                    type="button"
                    onClick={() => setTab(item.key)}
                    // 折叠后没有文字了，用原生 title 兜住「这是哪一页」
                    title={collapsed ? item.label : undefined}
                    aria-label={item.label}
                    className={cn(
                      'flex h-11 w-full items-center gap-3 rounded-box text-left',
                      'transition-colors duration-100 outline-none',
                      'focus-visible:ring-2 focus-visible:ring-brand/30',
                      // 窄屏也是纯图标：文字不显示，图标居中
                      collapsed
                        ? 'justify-center px-0'
                        : 'justify-center px-0 sm:justify-start sm:px-2.5',
                      selected
                        ? 'bg-brand-soft font-medium text-brand'
                        : 'text-ink-2 hover:bg-surface-2 hover:text-ink-1',
                    )}
                  >
                    <Glyph size={18} strokeWidth={1.7} className="shrink-0" />
                    {collapsed ? null : (
                      <span className="hidden truncate text-title sm:inline">{item.label}</span>
                    )}
                  </button>
                )
              })}
            </nav>

            <div className="flex flex-col gap-0.5 border-t border-line p-2">
              <button
                type="button"
                onClick={() => setCollapsed((value) => !value)}
                title={collapsed ? '展开侧栏' : '折叠侧栏'}
                aria-label={collapsed ? '展开侧栏' : '折叠侧栏'}
                className={cn(
                  // 窄屏固定成图标栏，折叠/展开没有意义，按钮藏起来
                  'hidden w-full items-center gap-2 rounded-box py-2 text-meta text-ink-2 sm:flex',
                  'transition-colors duration-100 outline-none hover:bg-surface-2 hover:text-ink-1',
                  'focus-visible:ring-2 focus-visible:ring-brand/30',
                  collapsed
                    ? 'justify-center px-0'
                    : 'justify-center px-0 sm:justify-start sm:px-2.5',
                )}
              >
                {collapsed ? (
                  <PanelLeftOpen size={14} strokeWidth={1.7} className="shrink-0" />
                ) : (
                  <PanelLeftClose size={14} strokeWidth={1.7} className="shrink-0" />
                )}
                {collapsed ? null : <span className="hidden sm:inline">折叠侧栏</span>}
              </button>

              <button
                type="button"
                onClick={onBack}
                title={collapsed ? '返回聊天' : undefined}
                aria-label="返回聊天"
                className={cn(
                  'flex w-full items-center gap-2 rounded-box py-2 text-meta text-ink-2',
                  'transition-colors duration-100 outline-none hover:bg-surface-2 hover:text-ink-1',
                  'focus-visible:ring-2 focus-visible:ring-brand/30',
                  collapsed
                    ? 'justify-center px-0'
                    : 'justify-center px-0 sm:justify-start sm:px-2.5',
                )}
              >
                <ArrowLeft size={14} strokeWidth={1.7} className="shrink-0" />
                {collapsed ? null : <span className="hidden sm:inline">返回聊天</span>}
              </button>
            </div>
          </aside>

          {/* ---------------- 右侧内容 ---------------- */}
          <div className="flex min-w-0 flex-1 flex-col">
            {/* 顶栏只回答「我在哪一页」：账号、登录阶段、刷新都在页面里，
                不在顶栏再抄一份 */}
            <header className="flex h-topbar shrink-0 items-center border-b border-line px-3 sm:px-4">
              <div className="min-w-0">
                <h1 className="truncate text-title font-semibold text-ink-1">{active.label}</h1>
                <p className="truncate text-meta text-ink-3">{active.desc}</p>
              </div>
            </header>

            <main className="min-h-0 flex-1 overflow-y-auto p-3 sm:p-4">
              {tab === 'overview' && <Overview data={overview} error={error} />}
              {tab === 'nodes' && <Nodes />}
              {tab === 'logs' && <Logs />}
              {tab === 'settings' && <Settings />}
              {tab === 'debug' && <Debug />}
            </main>
          </div>

          <ToastViewport />
        </div>
      </TooltipProvider>
    </ToastProvider>
  )
}
