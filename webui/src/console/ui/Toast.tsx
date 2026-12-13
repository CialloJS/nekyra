import * as ToastPrimitive from '@radix-ui/react-toast'
import { X } from 'lucide-react'
import { cn } from './cn'
import { StatusDot, type Tone } from './Status'

/** Toast 需要一个 Provider 和一个 Viewport，挂在控制台根部。 */
export const ToastProvider = ToastPrimitive.Provider

export function ToastViewport() {
  return (
    <ToastPrimitive.Viewport className="fixed right-4 bottom-4 z-50 flex w-72 max-w-[calc(100vw-2rem)] flex-col gap-2 outline-none" />
  )
}

/** 一条提示。语气由圆点颜色表达，不铺彩色底板。 */
export function Toast({
  open,
  onOpenChange,
  tone = 'brand',
  title,
  description,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  tone?: Tone
  title: string
  description?: string
}) {
  return (
    <ToastPrimitive.Root
      open={open}
      onOpenChange={onOpenChange}
      duration={3200}
      className={cn(
        'flex items-start gap-2.5 rounded-card bg-surface-1 p-3 shadow-pop',
        'border border-line',
      )}
    >
      <StatusDot tone={tone} className="mt-[5px]" />
      <div className="min-w-0 flex-1">
        <ToastPrimitive.Title className="text-meta font-semibold text-ink-1">
          {title}
        </ToastPrimitive.Title>
        {description ? (
          <ToastPrimitive.Description className="mt-0.5 text-micro text-ink-3">
            {description}
          </ToastPrimitive.Description>
        ) : null}
      </div>
      <ToastPrimitive.Close
        aria-label="关闭"
        className={cn(
          'grid size-5 shrink-0 place-items-center rounded-ctl text-ink-3 outline-none',
          'transition-colors duration-100 hover:bg-surface-2 hover:text-ink-1',
        )}
      >
        <X size={12} />
      </ToastPrimitive.Close>
    </ToastPrimitive.Root>
  )
}
