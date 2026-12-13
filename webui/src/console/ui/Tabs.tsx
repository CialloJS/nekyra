import * as TabsPrimitive from '@radix-ui/react-tabs'
import type { ComponentPropsWithoutRef } from 'react'
import { cn } from './cn'

/**
 * 分段切换。键盘左右键、aria-selected 由 Radix 负责，
 * 视觉就是「浅灰凹槽 + 白色选中块」，和聊天界面的分段控件一致。
 */
export const Tabs = TabsPrimitive.Root

export function TabsList({
  className,
  ...props
}: ComponentPropsWithoutRef<typeof TabsPrimitive.List>) {
  return (
    <TabsPrimitive.List
      className={cn('inline-flex items-center gap-1 rounded-box bg-surface-2 p-1', className)}
      {...props}
    />
  )
}

export function TabsTrigger({
  className,
  ...props
}: ComponentPropsWithoutRef<typeof TabsPrimitive.Trigger>) {
  return (
    <TabsPrimitive.Trigger
      className={cn(
        'h-7 rounded-ctl px-3 text-meta font-medium text-ink-2 outline-none',
        'transition-colors duration-100 hover:text-ink-1',
        'focus-visible:ring-2 focus-visible:ring-brand/30',
        'data-[state=active]:bg-surface-1 data-[state=active]:text-ink-1',
        'data-[state=active]:shadow-sm',
        className,
      )}
      {...props}
    />
  )
}

export function TabsContent({
  className,
  ...props
}: ComponentPropsWithoutRef<typeof TabsPrimitive.Content>) {
  return <TabsPrimitive.Content className={cn('outline-none', className)} {...props} />
}
