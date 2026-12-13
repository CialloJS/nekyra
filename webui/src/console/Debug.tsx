// 调试：OneBot 动作调试台。
//
// 左边是支持的动作清单，点一条就填好名字和参数样例；右边填参数、点发送，
// 结果按原始 JSON 摆出来。走的是 `/api/console/onebot`，和外部框架调 HTTP
// 接口是同一条路，所以这里看到的就是下游真实会拿到的响应。

import { Play, RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { api } from '../api'
import type { ConsoleAction, ConsoleOnebotResult } from '../types'
import { Alert, Button, Card, CardBody, CardHeader, CardHint, CardTitle, Field, Input, Textarea, cn } from './ui'

/** 常用动作的参数样例：点一下就能直接发，省得手打字段名。 */
const SAMPLES: Record<string, unknown> = {
  send_private_msg: { user_id: 0, message: '你好' },
  send_group_msg: { group_id: 0, message: '你好' },
  send_msg: { message_type: 'private', user_id: 0, message: '你好' },
  send_group_forward_msg: { group_id: 0, messages: [] },
  get_msg: { message_id: 0 },
  get_forward_msg: { id: '' },
  get_group_msg_history: { group_id: 0, count: 10 },
  get_friend_msg_history: { user_id: 0, count: 10 },
  get_stranger_info: { user_id: 0 },
  get_group_info: { group_id: 0 },
  get_group_member_list: { group_id: 0 },
  get_group_member_info: { group_id: 0, user_id: 0 },
  set_group_ban: { group_id: 0, user_id: 0, duration: 600 },
  set_group_whole_ban: { group_id: 0, enable: true },
  set_group_kick: { group_id: 0, user_id: 0 },
  set_group_card: { group_id: 0, user_id: 0, card: '新名片' },
  set_group_name: { group_id: 0, group_name: '新群名' },
  set_group_leave: { group_id: 0 },
  delete_msg: { message_id: 0 },
  set_msg_emoji_like: { message_id: 0, emoji_id: '128512' },
  send_like: { user_id: 0, times: 10 },
  send_poke: { user_id: 0 },
  set_friend_add_request: { flag: '', approve: true },
  set_group_add_request: { flag: '', sub_type: 'add', approve: true },
}

/** 参数样例转成编辑器里的文本。 */
function sampleText(name: string): string {
  const sample = SAMPLES[name]
  return sample ? JSON.stringify(sample, null, 2) : '{}'
}

export default function Debug() {
  const [actions, setActions] = useState<ConsoleAction[]>([])
  const [keyword, setKeyword] = useState('')
  const [action, setAction] = useState('get_login_info')
  const [params, setParams] = useState('{}')
  const [result, setResult] = useState<ConsoleOnebotResult | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)

  const load = useCallback(async () => {
    try {
      const value = await api.consoleActions()
      setActions(value.actions)
      setError('')
    } catch (err) {
      setError((err as Error).message)
    }
  }, [])

  useEffect(() => {
    void load()
  }, [load])

  const shown = useMemo(() => {
    const key = keyword.trim().toLowerCase()
    if (!key) return actions
    return actions.filter(
      (item) => item.name.toLowerCase().includes(key) || item.desc.includes(keyword.trim()),
    )
  }, [actions, keyword])

  /** 点清单里的一条：填上名字，参数换成样例。 */
  const pick = (name: string) => {
    setAction(name)
    setParams(sampleText(name))
    setResult(null)
    setError('')
  }

  const run = async () => {
    setBusy(true)
    setError('')
    setResult(null)
    try {
      const trimmed = params.trim()
      const parsed = trimmed === '' ? {} : JSON.parse(trimmed)
      setResult(await api.consoleOnebot(action.trim(), parsed))
    } catch (err) {
      setError((err as Error).message)
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="flex flex-col gap-3">
      <div className="flex items-center justify-between gap-3">
        <span className="text-meta text-ink-3">
          调的是当前进程里真实的分发器，和外部框架走 HTTP 接口完全一致。
        </span>
        <Button variant="ghost" size="sm" disabled={busy} onClick={() => void load()}>
          <RefreshCw size={14} />
          刷新清单
        </Button>
      </div>

      {error ? <Alert tone="err">{error}</Alert> : null}

      <div className="grid items-start gap-3 lg:grid-cols-[300px_minmax(0,1fr)]">
        {/* ---------------- 动作清单 ---------------- */}
        <Card>
          <CardHeader>
            <CardTitle>动作清单</CardTitle>
            <CardHint>共 {actions.length} 个，点一条填进右侧。</CardHint>
          </CardHeader>
          <CardBody className="flex flex-col gap-2">
            <Input
              placeholder="按名字或说明搜索"
              value={keyword}
              onChange={(event) => setKeyword(event.target.value)}
            />
            <div className="flex max-h-96 flex-col gap-0.5 overflow-y-auto">
              {shown.map((item) => (
                <button
                  className={cn(
                    'flex w-full flex-col gap-0.5 rounded-box px-2 py-1.5 text-left',
                    'transition-colors duration-100 outline-none',
                    'focus-visible:ring-2 focus-visible:ring-brand/30',
                    item.name === action
                      ? 'bg-brand-soft'
                      : 'hover:bg-surface-2',
                  )}
                  key={item.name}
                  onClick={() => pick(item.name)}
                >
                  <span
                    className={cn(
                      'font-mono text-meta',
                      item.name === action ? 'font-medium text-brand' : 'text-ink-1',
                    )}
                  >
                    {item.name}
                  </span>
                  <span className="truncate text-micro text-ink-3">{item.desc}</span>
                </button>
              ))}
              {shown.length === 0 ? (
                <p className="px-2 py-1 text-meta text-ink-3">没有匹配的动作。</p>
              ) : null}
            </div>
          </CardBody>
        </Card>

        {/* ---------------- 请求 + 响应 ---------------- */}
        <div className="flex min-w-0 flex-col gap-3">
          <Card>
            <CardHeader>
              <CardTitle>请求</CardTitle>
              <CardHint>action 名 + JSON 参数，参数必须是对象。</CardHint>
            </CardHeader>
            <CardBody className="flex flex-col gap-3">
              <Field label="action">
                <Input
                  className="font-mono text-meta"
                  list="console-action-names"
                  value={action}
                  onChange={(event) => setAction(event.target.value)}
                />
                <datalist id="console-action-names">
                  {actions.map((item) => (
                    <option key={item.name} value={item.name} />
                  ))}
                </datalist>
              </Field>
              <Field label="params">
                <Textarea
                  className="min-h-48"
                  spellCheck={false}
                  value={params}
                  onChange={(event) => setParams(event.target.value)}
                />
              </Field>
            </CardBody>
            <div className="flex items-center justify-start gap-2 border-t border-line px-4 py-3">
              <Button variant="primary" size="sm" disabled={busy} onClick={() => void run()}>
                <Play size={14} />
                {busy ? '调用中…' : '发送'}
              </Button>
            </div>
          </Card>

          <Card>
            <CardHeader>
              <CardTitle>响应</CardTitle>
              <CardHint>
                {result ? `耗时 ${result.elapsed_ms} ms` : '原始 JSON，未做任何改写。'}
              </CardHint>
            </CardHeader>
            <CardBody>
              <pre className="max-h-80 overflow-auto rounded-box bg-rail p-3 font-mono text-meta text-ink-2">
                {result ? JSON.stringify(result.response, null, 2) : '（还没有调用）'}
              </pre>
            </CardBody>
          </Card>
        </div>
      </div>
    </div>
  )
}
