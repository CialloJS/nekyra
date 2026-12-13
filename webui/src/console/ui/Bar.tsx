import { cn } from './cn'

/**
 * 一个读数。值变了就换 key 重新淡入一次 —— 这是全站唯一的动效。
 * 用 inline-block 是因为 key 变化会重建元素，行内元素的高度抖动会传染给整行。
 */
export function Reading({ value, className }: { value: string; className?: string }) {
  return (
    <span className={cn('inline-block animate-fade-in', className)} key={value}>
      {value}
    </span>
  )
}

/**
 * 核心块网格：每个 CPU 核心一个小方块，格子里写核心号，颜色按占用分层。
 *
 * 和内存面板同一套配色逻辑：安静时是轨道灰，忙起来才点亮成强调色，
 * ≥90% 才给错误红 —— 没有黄色档：满屏黄要么是误报，要么把真正的警告淹没。
 */
export function CoreGrid({ values, className }: { values: number[]; className?: string }) {
  const columns = Math.min(8, Math.max(1, values.length))
  return (
    <div
      className={cn('grid gap-1', className)}
      style={{ gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))` }}
    >
      {values.map((value, index) => (
        <span
          className={cn(
            'grid h-6 place-items-center rounded-[4px] text-[10px] font-medium tabular-nums transition-colors duration-300',
            value >= 90
              ? 'bg-err text-white'
              : value >= 25
                ? 'bg-brand text-white'
                : 'bg-surface-3 text-ink-3',
          )}
          key={index}
          title={`核心 ${index} · ${value}%`}
        >
          {index}
        </span>
      ))}
    </div>
  )
}

/**
 * 分段条：一条轨道里按比例铺几段颜色，剩下的留成轨道底色。
 *
 * 内存只有一条总量，单色条说不清「是谁吃的」；分段让本进程（强调色）
 * 和系统其他（灰）同框对比，图例由页面自己排。
 *
 * `min` 是这段的最小可视宽度（百分比）：本进程相对总内存常常不到 0.1%，
 * 不设下限就只剩一个亚像素的蓝点，等于没画。这是可视化下限，不是造假
 * —— 真实数字以图例为准。
 */
export function SegmentBar({
  max,
  segments,
  className,
}: {
  max: number
  segments: { value: number; className: string; label: string; min?: number }[]
  className?: string
}) {
  return (
    <span className={cn('flex h-1.5 w-full overflow-hidden rounded-pill bg-surface-3', className)}>
      {max > 0
        ? segments.map((item) => (
            <span
              aria-hidden
              className={cn('h-full transition-[width] duration-300 ease-out', item.className)}
              key={item.label}
              style={{
                width: `${Math.min(100, Math.max(item.min ?? 0, (item.value / max) * 100))}%`,
              }}
            />
          ))
        : null}
    </span>
  )
}
