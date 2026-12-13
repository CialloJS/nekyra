import { useEffect, useState } from 'react'
import { userAvatar, userAvatarFallback, type AvatarSize } from '../../avatar'
import { cn } from './cn'

/** 开放三档：侧栏 40、头卡 48、主视觉区 64。要新的尺寸就显式加，避免到处传任意像素。 */
const SIZE = {
  40: 'size-10',
  48: 'size-12',
  64: 'size-16',
} as const

/**
 * 展示尺寸 → 请求尺寸。
 *
 * qlogo 只认 0/40/100/140/640 这几档，传 48 会被当成非法参数。
 * 头卡要 48px，就用 100 那档拿图再缩到 48 —— 高分屏下也不会糊。
 */
const FETCH: Record<keyof typeof SIZE, AvatarSize> = {
  40: 40,
  48: 100,
  64: 140,
}

/**
 * 账号头像。
 *
 * 取图和聊天页左侧竖栏完全一致：直接拼 qlogo 拿真头像，不经后端；
 * 主域名失败换备用域名，两个都失败才退回昵称首字，不出现破图。
 */
export function AccountAvatar({
  uin,
  nickname,
  size = 40,
  className,
}: {
  uin: number
  nickname: string
  size?: keyof typeof SIZE
  className?: string
}) {
  const [src, setSrc] = useState(() => (uin > 0 ? userAvatar(uin, FETCH[size]) : ''))

  useEffect(() => {
    setSrc(uin > 0 ? userAvatar(uin, FETCH[size]) : '')
  }, [uin, size])

  if (!src) {
    return (
      <span
        className={cn(
          'grid shrink-0 place-items-center rounded-pill bg-brand font-semibold text-white',
          SIZE[size],
          size === 48 ? 'text-body' : 'text-meta',
          className,
        )}
      >
        {(nickname || '?').slice(0, 1)}
      </span>
    )
  }

  return (
    <img
      src={src}
      alt=""
      className={cn('shrink-0 rounded-pill bg-surface-2 object-cover', SIZE[size], className)}
      onError={() =>
        setSrc((prev) => (prev.startsWith('https://q1.') ? userAvatarFallback(uin, FETCH[size]) : ''))
      }
    />
  )
}
