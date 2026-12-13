import { Slot } from '@radix-ui/react-slot'
import type { ButtonHTMLAttributes } from 'react'
import { cn } from './cn'

export type ButtonVariant = 'primary' | 'secondary' | 'ghost' | 'danger'
export type ButtonSize = 'sm' | 'md'

/** 和聊天界面同一套按钮：品牌蓝实心 / 浅灰底 / 纯文字。没有渐变、没有投影。 */
const BASE =
  'inline-flex shrink-0 items-center justify-center gap-1.5 whitespace-nowrap rounded-ctl ' +
  'font-medium transition-colors duration-100 outline-none select-none ' +
  'focus-visible:ring-2 focus-visible:ring-brand/30 ' +
  'disabled:pointer-events-none disabled:opacity-45'

const VARIANT: Record<ButtonVariant, string> = {
  primary: 'bg-brand text-white hover:bg-brand-hover',
  secondary: 'bg-surface-2 text-ink-1 hover:bg-surface-3',
  ghost: 'text-ink-2 hover:bg-surface-2 hover:text-ink-1',
  danger: 'bg-err text-white hover:opacity-90',
}

const SIZE: Record<ButtonSize, string> = {
  sm: 'h-7 px-2.5 text-meta',
  md: 'h-8 px-3 text-body',
}

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: ButtonVariant
  size?: ButtonSize
  /** 渲染成子元素（例如把按钮语义套到 <a> 上） */
  asChild?: boolean
}

export function Button({
  variant = 'secondary',
  size = 'md',
  asChild = false,
  className,
  ...props
}: ButtonProps) {
  const Comp = asChild ? Slot : 'button'
  return <Comp className={cn(BASE, VARIANT[variant], SIZE[size], className)} {...props} />
}
