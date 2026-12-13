import type { HTMLAttributes } from 'react'
import { cn } from './cn'

/**
 * 卡片：白底 + 12px 圆角 + 一条极淡描边 + 顶部内高光。
 *
 * 层次靠两件事：白卡片落在灰底上的明度差、1px 描边给的轮廓。
 * 不用外阴影 —— 卡片是「贴在面板上的仪表」，不是浮起来的浮层。
 */
export function Card({ className, ...props }: HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      className={cn('rounded-card border border-line bg-surface-1 shadow-inset', className)}
      {...props}
    />
  )
}

export function CardHeader({ className, ...props }: HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      className={cn('flex items-start justify-between gap-3 border-b border-line px-5 py-3.5', className)}
      {...props}
    />
  )
}

export function CardTitle({ className, ...props }: HTMLAttributes<HTMLHeadingElement>) {
  return <h2 className={cn('text-title font-semibold text-ink-1', className)} {...props} />
}

export function CardHint({ className, ...props }: HTMLAttributes<HTMLParagraphElement>) {
  return <p className={cn('mt-0.5 text-meta text-ink-3', className)} {...props} />
}

export function CardBody({ className, ...props }: HTMLAttributes<HTMLDivElement>) {
  return <div className={cn('p-5', className)} {...props} />
}

export function CardFoot({ className, ...props }: HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      className={cn('flex items-center justify-end gap-2 border-t border-line px-5 py-3.5', className)}
      {...props}
    />
  )
}
