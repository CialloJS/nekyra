import type {
  InputHTMLAttributes,
  LabelHTMLAttributes,
  ReactNode,
  TextareaHTMLAttributes,
} from 'react'
import { cn } from './cn'

/** 输入框：浅灰填充 + 无描边，聚焦时描一圈品牌蓝。和聊天输入框一致。 */
const FIELD =
  'w-full rounded-box bg-surface-2 px-3 text-body text-ink-1 outline-none ' +
  'transition-colors duration-100 placeholder:text-ink-3 ' +
  'focus:ring-2 focus:ring-brand/30 ' +
  'disabled:cursor-not-allowed disabled:opacity-50'

export function Input({ className, ...props }: InputHTMLAttributes<HTMLInputElement>) {
  return <input className={cn(FIELD, 'h-8', className)} {...props} />
}

/** 等宽输入：账号、端点、JSON 这些内容用等宽读起来才不出错 */
export function MonoInput({ className, ...props }: InputHTMLAttributes<HTMLInputElement>) {
  return <Input className={cn('font-mono tabular-nums', className)} {...props} />
}

export function Textarea({ className, ...props }: TextareaHTMLAttributes<HTMLTextAreaElement>) {
  return (
    <textarea
      className={cn(FIELD, 'min-h-20 resize-y py-2 font-mono text-meta', className)}
      {...props}
    />
  )
}

export function Label({ className, ...props }: LabelHTMLAttributes<HTMLLabelElement>) {
  return <label className={cn('text-meta font-medium text-ink-2', className)} {...props} />
}

/**
 * 表单一行：标题 + 控件 + 说明。
 *
 * 标题用 <span> 而不是 <label>：里面的控件可能是 Select 或 Switch，
 * 套 label 会让点标题误触控件。
 */
export function Field({
  label,
  hint,
  className,
  children,
}: {
  label: string
  hint?: string
  className?: string
  children: ReactNode
}) {
  return (
    <div className={cn('flex flex-col gap-1.5', className)}>
      <span className="text-meta font-medium text-ink-2">{label}</span>
      {children}
      {hint ? <span className="text-micro text-ink-3">{hint}</span> : null}
    </div>
  )
}
