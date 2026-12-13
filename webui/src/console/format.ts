// 控制台里几处共用的格式化：登录阶段、运行时长、时间戳。

/** 与后端 `LoginSnapshot.phase` 一一对应：waiting / scan / online / offline。 */
const PHASES: Record<string, string> = {
  waiting: '正在连接客户端',
  scan: '等待扫码',
  online: '已登录',
  offline: '已掉线',
}

export function phaseLabel(phase: string): string {
  return PHASES[phase] ?? phase ?? '未知'
}

/** 阶段 → 状态色档位：绿 / 黄 / 红，直接对应状态胶囊的 tone。 */
export function phaseTone(phase: string): 'run' | 'warn' | 'err' {
  if (phase === 'online') return 'run'
  if (phase === 'waiting' || phase === 'scan') return 'warn'
  return 'err'
}

/** 秒数转「3 小时 12 分」。 */
export function duration(seconds: number): string {
  if (seconds < 60) return `${seconds} 秒`
  const minutes = Math.floor(seconds / 60)
  if (minutes < 60) return `${minutes} 分 ${seconds % 60} 秒`
  const hours = Math.floor(minutes / 60)
  if (hours < 24) return `${hours} 小时 ${minutes % 60} 分`
  return `${Math.floor(hours / 24)} 天 ${hours % 24} 小时`
}

/** Unix 毫秒转 `HH:MM:SS`。 */
export function clock(ms: number): string {
  const date = new Date(ms)
  const pad = (value: number) => String(value).padStart(2, '0')
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`
}

/** 字节转「1.2 GB」。给主机资源用，1024 进制。 */
export function bytes(value: number): string {
  if (!value) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  let size = value
  let unit = 0
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024
    unit += 1
  }
  // 到 MB 以上才留一位小数，字节和 KB 取整就够了
  return `${unit >= 2 ? size.toFixed(1) : Math.round(size)} ${units[unit]}`
}

/** 日志级别。只用来上色，取不到就按普通行处理。 */
export type LogLevel = 'error' | 'warn' | 'debug' | ''

export function levelOf(text: string): LogLevel {
  if (/\bERROR\b/.test(text)) return 'error'
  if (/\bWARN\b/.test(text)) return 'warn'
  if (/\b(DEBUG|TRACE)\b/.test(text)) return 'debug'
  return ''
}

/** 级别 → 行文字色。普通行是正文色，DEBUG 直接淡掉。 */
export const LEVEL_CLASS: Record<LogLevel, string> = {
  error: 'text-err',
  warn: 'text-warn',
  debug: 'text-ink-3',
  '': 'text-ink-2',
}

/** 订阅器自己已经带了时间戳，这里把它剥掉，避免和左边那列重复。 */
export function bodyOf(text: string): string {
  return text.replace(/^\d{4}-\d{2}-\d{2}T[\d:.]+Z\s*/, '')
}
