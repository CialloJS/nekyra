import type { ReactNode } from 'react'
import { cn } from './cn'

export type AlertTone = 'err' | 'run' | 'info'

/** 提示条：错误红 / 成功绿 / 中性灰。色块来自语义色的低透明度版。 */
const TONE: Record<AlertTone, string> = {
  err: 'border-err/25 bg-err/10 text-err',
  run: 'border-run/25 bg-run/10 text-run',
  info: 'border-line bg-surface-2 text-ink-2',
}

export function Alert({
  tone = 'info',
  className,
  children,
}: {
  tone?: AlertTone
  className?: string
  children: ReactNode
}) {
  return (
    <div className={cn('rounded-box border px-3 py-2 text-meta', TONE[tone], className)}>
      {children}
    </div>
  )
}
