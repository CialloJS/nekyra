// 系统设置：当前生效的值，只读。
//
// 这一页的定位是「对着看」，不是「在这儿改」。真正的写入仍然走配置文件：
// 改配置 → 重启 → 回这里确认，比在网页上做一个半吊子的表单可靠。

import { RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useState } from 'react'
import { api } from '../api'
import type { ConsoleSettings } from '../types'
import { Alert, Button, Card, CardHint, CardHeader, CardTitle } from './ui'

export default function Settings() {
  const [data, setData] = useState<ConsoleSettings | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)

  const load = useCallback(async () => {
    setBusy(true)
    try {
      setData(await api.consoleSettings())
      setError('')
    } catch (err) {
      setError((err as Error).message)
    } finally {
      setBusy(false)
    }
  }, [])

  useEffect(() => {
    void load()
  }, [load])

  if (!data) {
    return (
      <div className="grid place-items-center py-24 text-meta text-ink-3">
        {error || '正在读取…'}
      </div>
    )
  }

  const groups: { title: string; desc: string; rows: [string, string][] }[] = [
    {
      title: '日志',
      desc: '输出到哪里、什么级别',
      rows: [
        ['级别', data.log.level],
        ['终端颜色', data.log.color ? '开' : '关'],
      ],
    },
    {
      title: 'OneBot',
      desc: '事件上报的行为',
      rows: [
        ['上报自己发的消息', data.onebot.report_self ? '是' : '否'],
        ['心跳间隔', `${data.onebot.heartbeat_ms} ms`],
        ['消息格式', data.onebot.post_format],
      ],
    },
    {
      title: 'WebUI',
      desc: '这个页面的监听地址',
      rows: [['监听地址', `${data.webui.host}:${data.webui.port}`]],
    },
  ]

  return (
    <div className="flex flex-col gap-4">
      <div className="flex items-center justify-between gap-3">
        <span className="text-meta text-ink-3">{data.note}</span>
        <Button variant="ghost" size="sm" disabled={busy} onClick={() => void load()}>
          <RefreshCw size={14} />
          {busy ? '读取中…' : '刷新'}
        </Button>
      </div>

      {error ? <Alert tone="err">{error}</Alert> : null}

      <div className="grid items-start gap-4 lg:grid-cols-3">
        {groups.map((group) => (
          <Card key={group.title}>
            <CardHeader>
              <CardTitle>{group.title}</CardTitle>
              <CardHint>{group.desc}</CardHint>
            </CardHeader>
            <div className="divide-y divide-line px-4 py-1">
              {group.rows.map(([label, value]) => (
                <div className="flex items-baseline justify-between gap-3 py-2.5" key={label}>
                  <span className="shrink-0 text-body text-ink-2">{label}</span>
                  <span className="truncate text-body tabular-nums text-ink-1">{value}</span>
                </div>
              ))}
            </div>
          </Card>
        ))}
      </div>
    </div>
  )
}
