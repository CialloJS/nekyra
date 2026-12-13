// 日志：后端那份内存环形缓冲的实时镜像。
//
// 终端里怎么输出，这里就怎么显示——同一条记录两处各拿一份，不额外加工。
// 两秒拉一次；「跟随最新」勾着时自动滚到底，用户往上翻了就先别动。

import { RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { api } from '../api'
import type { LogLine } from '../types'
import { clock, LEVEL_CLASS, bodyOf, levelOf } from './format'
import { Alert, Button, Switch, cn } from './ui'

export default function Logs() {
  const [lines, setLines] = useState<LogLine[]>([])
  const [error, setError] = useState('')
  const [auto, setAuto] = useState(true)
  const boxRef = useRef<HTMLDivElement | null>(null)

  const load = useCallback(async () => {
    try {
      const result = await api.consoleLogs(500)
      setLines(result.lines)
      setError('')
    } catch (err) {
      setError((err as Error).message)
    }
  }, [])

  useEffect(() => {
    void load()
    // 两秒一次：日志是流式的，间隔太长会像卡住
    const timer = window.setInterval(load, 2000)
    return () => window.clearInterval(timer)
  }, [load])

  // 只在「跟着看」时滚到底，否则用户翻上去看历史会被一次次拽回来
  useEffect(() => {
    const box = boxRef.current
    if (box && auto) box.scrollTop = box.scrollHeight
  }, [lines, auto])

  const clear = async () => {
    try {
      await api.consoleDebug('clear_logs')
      await load()
    } catch (err) {
      setError((err as Error).message)
    }
  }

  return (
    <div className="flex h-full min-h-0 flex-col gap-3">
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-3">
        <span className="text-meta text-ink-3">共 {lines.length} 行 · 每 2 秒刷新</span>
        <div className="flex items-center gap-1">
          <label className="mr-2 flex items-center gap-2 text-meta text-ink-2">
            <Switch checked={auto} onCheckedChange={setAuto} />
            跟随最新
          </label>
          <Button variant="ghost" size="sm" onClick={() => void load()}>
            <RefreshCw size={14} />
            刷新
          </Button>
          <Button variant="ghost" size="sm" onClick={() => void clear()}>
            <Trash2 size={14} />
            清空
          </Button>
        </div>
      </div>

      {error ? <Alert tone="err">{error}</Alert> : null}

      {/* 终端区：导航同款深底 + 等宽字，内部自己滚。
          这里不用 Card：Card 自带 bg-surface-1，会和 bg-rail 打架 */}
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden rounded-card border border-line bg-rail p-3 font-mono text-meta">
        <div ref={boxRef} className="min-h-0 flex-1 overflow-y-auto">
          {lines.length === 0 ? (
            <div className="text-ink-3">还没有日志</div>
          ) : (
            lines.map((line, index) => (
              <div
                className={cn('flex gap-2 py-px', LEVEL_CLASS[levelOf(line.text)])}
                key={`${line.time}-${index}`}
              >
                <span className="shrink-0 text-ink-3">{clock(line.time)}</span>
                <span className="whitespace-pre-wrap break-all">{bodyOf(line.text)}</span>
              </div>
            ))
          )}
        </div>
      </div>
    </div>
  )
}
