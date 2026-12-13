import type { ReactNode } from 'react'
import { cn } from './cn'

/** 状态色。idle 是中性态。 */
export type Tone = 'run' | 'warn' | 'err' | 'brand' | 'idle'

/**
 * 状态点的「环」色。
 *
 * 全是描边，没有一处填充 —— 这是控制台的元符号：状态只勾一圈轮廓，
 * 不发光、不呼吸、不用实心色块抢注意力。未配置用虚线环，一眼就能和
 * 「有值但异常」区分开。
 */
const RING: Record<Tone, string> = {
  run: 'border-run',
  warn: 'border-warn',
  err: 'border-err',
  brand: 'border-brand',
  idle: 'border-ink-3 border-dashed',
}

const TEXT: Record<Tone, string> = {
  run: 'text-run',
  warn: 'text-warn',
  err: 'text-err',
  brand: 'text-brand',
  idle: 'text-ink-2',
}

/** 10px 空心描边环。只表示状态，不发光、不呼吸。 */
export function StatusDot({ tone = 'idle', className }: { tone?: Tone; className?: string }) {
  return (
    <span
      aria-hidden
      className={cn(
        'inline-block size-2.5 shrink-0 rounded-pill border-2 bg-transparent',
        RING[tone],
        className,
      )}
    />
  )
}

/**
 * 状态胶囊：透明底 + 1px 描边，文字跟环同色。
 *
 * 原来用实底浅灰，在浅色主题里和卡片底色几乎同色，等于没边界；
 * 描边型在任何底色上都成立，也和「描边优先」这条约束一致。
 */
export function Chip({
  tone = 'idle',
  children,
  className,
}: {
  tone?: Tone
  children: ReactNode
  className?: string
}) {
  return (
    <span
      className={cn(
        'inline-flex items-center gap-1.5 rounded-pill border border-line-strong px-2 py-0.5',
        'text-meta font-medium whitespace-nowrap',
        TEXT[tone],
        className,
      )}
    >
      <StatusDot tone={tone} />
      {children}
    </span>
  )
}
