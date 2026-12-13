import * as SwitchPrimitive from '@radix-ui/react-switch'
import type { ComponentPropsWithoutRef } from 'react'
import { cn } from './cn'

type SwitchProps = ComponentPropsWithoutRef<typeof SwitchPrimitive.Root>

/** 开关：浅灰轨道 + 白色滑块，打开时轨道变品牌蓝。iOS 那种最普通的做法。 */
export function Switch({ className, ...props }: SwitchProps) {
  return (
    <SwitchPrimitive.Root
      className={cn(
        'relative inline-flex h-5 w-9 shrink-0 cursor-pointer items-center rounded-pill',
        'bg-surface-3 outline-none transition-colors duration-150',
        'focus-visible:ring-2 focus-visible:ring-brand/30',
        'data-[state=checked]:bg-brand',
        'disabled:cursor-not-allowed disabled:opacity-45',
        className,
      )}
      {...props}
    >
      <SwitchPrimitive.Thumb
        className={cn(
          'block size-4 rounded-pill bg-white shadow-sm transition-transform duration-150',
          'translate-x-0.5',
          'data-[state=checked]:translate-x-[18px]',
        )}
      />
    </SwitchPrimitive.Root>
  )
}
