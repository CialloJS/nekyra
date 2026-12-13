import * as SelectPrimitive from '@radix-ui/react-select'
import { Check, ChevronDown } from 'lucide-react'
import type { ReactNode } from 'react'
import { cn } from './cn'

/**
 * 下拉选择。typeahead、键盘导航由 Radix 负责，
 * 触发器长得和 Input 一样，放进表单不会跳出来。
 */
export function Select({
  value,
  onValueChange,
  placeholder = '请选择',
  disabled,
  className,
  children,
}: {
  value?: string
  onValueChange?: (value: string) => void
  placeholder?: string
  disabled?: boolean
  className?: string
  children: ReactNode
}) {
  return (
    <SelectPrimitive.Root value={value} onValueChange={onValueChange} disabled={disabled}>
      <SelectPrimitive.Trigger
        className={cn(
          'flex h-8 w-full items-center justify-between gap-2 rounded-box',
          'bg-surface-2 px-3 text-body text-ink-1 outline-none',
          'transition-colors duration-100',
          'focus:ring-2 focus:ring-brand/30',
          'disabled:cursor-not-allowed disabled:opacity-50',
          className,
        )}
      >
        <SelectPrimitive.Value placeholder={<span className="text-ink-3">{placeholder}</span>} />
        <SelectPrimitive.Icon>
          <ChevronDown size={14} className="text-ink-3" />
        </SelectPrimitive.Icon>
      </SelectPrimitive.Trigger>

      <SelectPrimitive.Portal>
        <SelectPrimitive.Content
          position="popper"
          sideOffset={4}
          className={cn(
            'z-50 min-w-[var(--radix-select-trigger-width)] overflow-hidden',
            'rounded-box bg-surface-1 shadow-pop',
          )}
        >
          <SelectPrimitive.Viewport className="p-1">{children}</SelectPrimitive.Viewport>
        </SelectPrimitive.Content>
      </SelectPrimitive.Portal>
    </SelectPrimitive.Root>
  )
}

export function SelectItem({ value, children }: { value: string; children: ReactNode }) {
  return (
    <SelectPrimitive.Item
      value={value}
      className={cn(
        'relative flex h-7 cursor-pointer items-center rounded-ctl pr-7 pl-2.5',
        'text-body text-ink-2 outline-none select-none',
        'data-[highlighted]:bg-surface-2 data-[highlighted]:text-ink-1',
        'data-[state=checked]:text-brand',
      )}
    >
      <SelectPrimitive.ItemText>{children}</SelectPrimitive.ItemText>
      <SelectPrimitive.ItemIndicator className="absolute right-2">
        <Check size={13} />
      </SelectPrimitive.ItemIndicator>
    </SelectPrimitive.Item>
  )
}
