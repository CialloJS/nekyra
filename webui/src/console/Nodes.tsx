// 节点配置：四类 OneBot 连接的增删改，保存后写回配置文件并立刻热更。
//
// 页面结构：顶部标签页分类（通用设置 / HTTP API / HTTP 客户端 / WS 服务端 /
// WS 客户端），里面一行一个设置项——开关型的标题说明在左、开关在右；
// 输入型的说明放行下方当帮助文字；上报地址与反向节点用折叠行，收起时只看
// 地址摘要，点开才编辑。
//
// 四类连接对应 OneBot 11 的四种接入方式：
//   HTTP API    —— 我们开接口，外部框架来调
//   HTTP 客户端 —— 我们当客户端，把事件 POST 到用户填的地址
//   WS 服务端   —— 我们开 WebSocket 服务，外部连进来收发
//   WS 客户端   —— 我们当客户端，主动连用户填的地址
//
// 只有 HTTP 监听地址（host/port）改不了：端口在进程启动时就 bind 出去了，
// 保存回执里会把这类改动标成「需要重启」。

import { ChevronDown, RefreshCw, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useState } from 'react'
import type { ReactNode } from 'react'
import { api } from '../api'
import type { ConsoleNodes, ConsoleNodesBody, HttpPostNode, ReverseWsNode } from '../types'
import {
  Alert,
  Button,
  Card,
  Field,
  Input,
  MonoInput,
  Select,
  SelectItem,
  Switch,
  Tabs,
  TabsContent,
  TabsList,
  TabsTrigger,
  cn,
} from './ui'

/** 把接口返回的 OneBot 那几段抽成草稿：只读的段落不进草稿。 */
function toBody(nodes: ConsoleNodes): ConsoleNodesBody {
  return {
    http: { ...nodes.onebot.http },
    ws: { ...nodes.onebot.ws },
    http_post: nodes.onebot.http_post.map((item) => ({ ...item })),
    reverse_ws: nodes.onebot.reverse_ws.map((item) => ({ ...item })),
    report_self: nodes.onebot.report_self,
    heartbeat_ms: nodes.onebot.heartbeat_ms,
    post_format: nodes.onebot.post_format,
  }
}

const NEW_POST: HttpPostNode = { enabled: true, url: '', token: '', timeout_ms: 5000 }
const NEW_REVERSE: ReverseWsNode = { url: '', token: '', reconnect_ms: 3000 }

/** 标签页的固定顺序；展开状态与记忆都按这个 key 来。 */
const TABS = ['general', 'http', 'post', 'ws', 'reverse'] as const
type TabKey = (typeof TABS)[number]

const TAB_STORAGE = 'nekyra-nodes-tab'

function initialTab(): TabKey {
  const saved = localStorage.getItem(TAB_STORAGE)
  return TABS.includes(saved as TabKey) ? (saved as TabKey) : 'general'
}

export default function Nodes() {
  const [nodes, setNodes] = useState<ConsoleNodes | null>(null)
  const [draft, setDraft] = useState<ConsoleNodesBody | null>(null)
  const [tab, setTab] = useState<TabKey>(initialTab)
  const [open, setOpen] = useState<Record<string, boolean>>({})
  const [dirty, setDirty] = useState(false)
  const [error, setError] = useState('')
  const [notice, setNotice] = useState('')
  const [busy, setBusy] = useState(false)

  const load = useCallback(async () => {
    setBusy(true)
    try {
      const fresh = await api.consoleNodes()
      setNodes(fresh)
      setDraft(toBody(fresh))
      setDirty(false)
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

  if (!nodes || !draft) {
    return (
      <div className="grid place-items-center py-24 text-meta text-ink-3">
        {error || '正在读取…'}
      </div>
    )
  }

  const patch = (next: Partial<ConsoleNodesBody>) => {
    setDraft((prev) => (prev ? { ...prev, ...next } : prev))
    setDirty(true)
  }

  const patchPost = (index: number, next: Partial<HttpPostNode>) => {
    setDraft((prev) =>
      prev
        ? {
            ...prev,
            http_post: prev.http_post.map((item, i) => (i === index ? { ...item, ...next } : item)),
          }
        : prev,
    )
    setDirty(true)
  }

  const patchReverse = (index: number, next: Partial<ReverseWsNode>) => {
    setDraft((prev) =>
      prev
        ? {
            ...prev,
            reverse_ws: prev.reverse_ws.map((item, i) => (i === index ? { ...item, ...next } : item)),
          }
        : prev,
    )
    setDirty(true)
  }

  const toggleOpen = (key: string) =>
    setOpen((prev) => ({ ...prev, [key]: !prev[key] }))

  const addPost = () => {
    patch({ http_post: [...draft.http_post, { ...NEW_POST }] })
    setOpen((prev) => ({ ...prev, [`post-${draft.http_post.length}`]: true }))
  }

  const removePost = (index: number) => {
    patch({ http_post: draft.http_post.filter((_, i) => i !== index) })
    setOpen((prev) => Object.fromEntries(Object.entries(prev).filter(([key]) => key !== `post-${index}`)))
  }

  const addReverse = () => {
    patch({ reverse_ws: [...draft.reverse_ws, { ...NEW_REVERSE }] })
    setOpen((prev) => ({ ...prev, [`reverse-${draft.reverse_ws.length}`]: true }))
  }

  const removeReverse = (index: number) => {
    patch({ reverse_ws: draft.reverse_ws.filter((_, i) => i !== index) })
    setOpen((prev) =>
      Object.fromEntries(Object.entries(prev).filter(([key]) => key !== `reverse-${index}`)),
    )
  }

  const save = async () => {
    setBusy(true)
    setError('')
    setNotice('')
    try {
      const result = await api.consoleSaveNodes(draft)
      const fresh = await api.consoleNodes()
      setNodes(fresh)
      setDraft(toBody(fresh))
      setDirty(false)
      setNotice(
        result.restart.length > 0
          ? `已保存。${result.restart.join('；')}`
          : '已保存，改动已生效。',
      )
    } catch (err) {
      setError((err as Error).message)
    } finally {
      setBusy(false)
    }
  }

  const switchTab = (key: string) => {
    const next = key as TabKey
    setTab(next)
    localStorage.setItem(TAB_STORAGE, next)
  }

  const badges: Partial<Record<TabKey, number>> = {
    post: draft.http_post.length,
    reverse: draft.reverse_ws.length,
  }

  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <span className="text-meta text-ink-3">
          {dirty ? '有未保存的修改。' : '保存即写回配置文件并热更；只有 HTTP 监听地址需要重启。'}
        </span>
        <div className="flex items-center gap-2">
          <Button variant="ghost" size="sm" disabled={busy} onClick={() => void load()}>
            <RefreshCw size={14} />
            重新读取
          </Button>
          <Button variant="primary" size="sm" disabled={busy} onClick={() => void save()}>
            {busy ? '处理中…' : '保存'}
          </Button>
        </div>
      </div>

      {error ? <Alert tone="err">{error}</Alert> : null}
      {notice ? <Alert tone="run">{notice}</Alert> : null}
      {!nodes.live ? (
        <Alert tone="info">OneBot 端点未启动，保存的改动要等下次启动才生效。</Alert>
      ) : null}

      {/* 标签页：一次只看一类连接 */}
      <Tabs value={tab} onValueChange={switchTab}>
        <TabsList>
          {TABS.map((key) => (
            <TabsTrigger key={key} value={key}>
              {TAB_LABEL[key]}
              {badges[key] ? (
                <span className="ml-1 rounded-pill bg-brand-soft px-1.5 text-micro text-brand">
                  {badges[key]}
                </span>
              ) : null}
            </TabsTrigger>
          ))}
        </TabsList>

        <TabsContent value="general">
          <Card className="mt-3">
            <div className="divide-y divide-line">
              <Row
                title="上报自己发的消息"
                desc="打开后，本账号在别的端发出的消息也会作为事件上报。默认关着：下游容易把「自己发的」当成「收到的」，自问自答。"
              >
                <Switch checked={draft.report_self} onCheckedChange={(value) => patch({ report_self: value })} />
              </Row>
              <BlockRow title="心跳间隔（毫秒）" help="正向与反向 WebSocket 都靠它判断连接还活着；0 表示不发心跳。">
                <Input
                  className="w-full sm:w-40"
                  type="number"
                  value={draft.heartbeat_ms}
                  onChange={(event) => patch({ heartbeat_ms: Number(event.target.value) || 0 })}
                />
              </BlockRow>
              <BlockRow
                title="消息格式"
                help="上报体里 message 的形态：array 是消息段数组，string 是 CQ 码。改动需要重启进程才生效。"
              >
                <Select
                  className="w-full sm:w-56"
                  value={draft.post_format}
                  onValueChange={(value) => patch({ post_format: value })}
                >
                  <SelectItem value="array">array（消息段数组）</SelectItem>
                  <SelectItem value="string">string（CQ 码）</SelectItem>
                </Select>
              </BlockRow>
            </div>

            {/* 只读部分：这些不归本页管 */}
            <div className="grid gap-x-8 gap-y-4 border-t border-line px-4 py-3 sm:grid-cols-2">
              <InfoRows
                title="QQNT"
                rows={[
                  ['主程序', nodes.qqnt.exe || '（自动探测）'],
                  ['app 目录', nodes.qqnt.app_dir || '（按主程序推断）'],
                  ['代理 DLL', nodes.qqnt.proxy_dll || '（同目录 nekyra_proton.dll）'],
                  ['回环通道端口', String(nodes.qqnt.channel_port)],
                ]}
              />
              <InfoRows
                title="WebUI 与日志"
                rows={[
                  ['监听地址', `${nodes.webui.host}:${nodes.webui.port}`],
                  ['访问口令', nodes.webui.token],
                  ['日志级别', nodes.log.level],
                  ['终端颜色', nodes.log.color ? '开' : '关'],
                ]}
              />
            </div>
          </Card>
        </TabsContent>

        <TabsContent value="http">
          <Card className="mt-3">
            <div className="divide-y divide-line">
              <Row
                title="启用 HTTP 服务端"
                desc="OneBot 作为 HTTP 服务端，提供 API 调用服务。关闭后调用这个端口会得到 503。"
              >
                <Switch
                  checked={draft.http.enabled}
                  onCheckedChange={(value) => patch({ http: { ...draft.http, enabled: value } })}
                />
              </Row>
              <BlockRow title="监听地址" help="改了需要重启进程才生效。">
                <MonoInput
                  className="w-full sm:w-56"
                  value={draft.http.host}
                  onChange={(event) => patch({ http: { ...draft.http, host: event.target.value } })}
                />
              </BlockRow>
              <BlockRow
                title="监听端口"
                help="改了需要重启进程才生效。外部框架 POST 到 http://地址:端口/ 调动作。"
              >
                <Input
                  className="w-full sm:w-40"
                  type="number"
                  value={draft.http.port}
                  onChange={(event) =>
                    patch({ http: { ...draft.http, port: Number(event.target.value) || 0 } })
                  }
                />
              </BlockRow>
              <BlockRow
                title="访问口令"
                help="留空不校验。调用时用 Authorization: Bearer 头或 ?access_token= 传入。"
              >
                <MonoInput
                  className="w-full sm:w-56"
                  value={draft.http.token}
                  onChange={(event) => patch({ http: { ...draft.http, token: event.target.value } })}
                />
              </BlockRow>
            </div>
          </Card>
        </TabsContent>

        <TabsContent value="post">
          <Card className="mt-3">
            <p className="border-b border-line px-4 py-3 text-meta text-ink-3">
              OneBot 作为 HTTP 客户端，向下面的地址 POST 事件，并处理对方返回的响应。
            </p>
            <div className="flex flex-col gap-2 p-4">
              {draft.http_post.length === 0 ? (
                <p className="text-meta text-ink-3">还没有上报地址，点下面「添加上报地址」。</p>
              ) : null}
              {draft.http_post.map((item, index) => (
                <NodeRow
                  key={index}
                  open={!!open[`post-${index}`]}
                  onToggle={() => toggleOpen(`post-${index}`)}
                  switchNode={
                    <Switch
                      checked={item.enabled}
                      onCheckedChange={(value) => patchPost(index, { enabled: value })}
                    />
                  }
                  summary={item.url || '（未填写地址）'}
                  summaryOff={!item.enabled}
                  meta={`超时 ${item.timeout_ms} ms`}
                >
                  <div className="grid gap-3 sm:grid-cols-2">
                    <Field label="上报地址" className="sm:col-span-2">
                      <MonoInput
                        placeholder="http://127.0.0.1:8080/onebot"
                        value={item.url}
                        onChange={(event) => patchPost(index, { url: event.target.value })}
                      />
                    </Field>
                    <Field label="口令（Bearer，可空）">
                      <MonoInput
                        value={item.token}
                        onChange={(event) => patchPost(index, { token: event.target.value })}
                      />
                    </Field>
                    <Field label="超时（毫秒）">
                      <Input
                        type="number"
                        value={item.timeout_ms}
                        onChange={(event) =>
                          patchPost(index, { timeout_ms: Number(event.target.value) || 0 })
                        }
                      />
                    </Field>
                  </div>
                  <div className="mt-3">
                    <Button variant="ghost" size="sm" onClick={() => removePost(index)}>
                      <Trash2 size={14} />
                      删除
                    </Button>
                  </div>
                </NodeRow>
              ))}
            </div>
            <div className="flex items-center justify-start gap-2 border-t border-line px-4 py-3">
              <Button variant="secondary" size="sm" onClick={addPost}>
                添加上报地址
              </Button>
            </div>
          </Card>
        </TabsContent>

        <TabsContent value="ws">
          <Card className="mt-3">
            <div className="divide-y divide-line">
              <Row
                title="启用正向 WebSocket"
                desc="OneBot 作为 WebSocket 服务端，接受连接，提供 API 调用与事件推送。复用 HTTP 端口，路径为 /ws。"
              >
                <Switch
                  checked={draft.ws.enabled}
                  onCheckedChange={(value) => patch({ ws: { ...draft.ws, enabled: value } })}
                />
              </Row>
              <BlockRow
                title="访问口令"
                help="留空时沿用 HTTP API 的口令；连接时同样用 Bearer 头或 ?access_token= 传入。"
              >
                <MonoInput
                  className="w-full sm:w-56"
                  value={draft.ws.token}
                  onChange={(event) => patch({ ws: { ...draft.ws, token: event.target.value } })}
                />
              </BlockRow>
            </div>
          </Card>
        </TabsContent>

        <TabsContent value="reverse">
          <Card className="mt-3">
            <p className="border-b border-line px-4 py-3 text-meta text-ink-3">
              OneBot 作为 WebSocket 客户端，主动连接下面的地址，提供 API 调用与事件推送。
            </p>
            <div className="flex flex-col gap-2 p-4">
              {draft.reverse_ws.length === 0 ? (
                <p className="text-meta text-ink-3">还没有反向节点，点下面「添加反向节点」。</p>
              ) : null}
              {draft.reverse_ws.map((item, index) => (
                <NodeRow
                  key={index}
                  open={!!open[`reverse-${index}`]}
                  onToggle={() => toggleOpen(`reverse-${index}`)}
                  summary={item.url || '（未填写地址）'}
                  meta={`重连 ${item.reconnect_ms} ms`}
                >
                  <div className="grid gap-3 sm:grid-cols-2">
                    <Field label="连接地址" className="sm:col-span-2">
                      <MonoInput
                        placeholder="ws://127.0.0.1:8080/onebot/v11/ws"
                        value={item.url}
                        onChange={(event) => patchReverse(index, { url: event.target.value })}
                      />
                    </Field>
                    <Field label="口令（Bearer，可空）">
                      <MonoInput
                        value={item.token}
                        onChange={(event) => patchReverse(index, { token: event.target.value })}
                      />
                    </Field>
                    <Field label="重连间隔（毫秒）">
                      <Input
                        type="number"
                        value={item.reconnect_ms}
                        onChange={(event) =>
                          patchReverse(index, { reconnect_ms: Number(event.target.value) || 0 })
                        }
                      />
                    </Field>
                  </div>
                  <div className="mt-3">
                    <Button variant="ghost" size="sm" onClick={() => removeReverse(index)}>
                      <Trash2 size={14} />
                      删除
                    </Button>
                  </div>
                </NodeRow>
              ))}
            </div>
            <div className="flex items-center justify-start gap-2 border-t border-line px-4 py-3">
              <Button variant="secondary" size="sm" onClick={addReverse}>
                添加反向节点
              </Button>
            </div>
          </Card>
        </TabsContent>
      </Tabs>
    </div>
  )
}

const TAB_LABEL: Record<TabKey, string> = {
  general: '通用设置',
  http: 'HTTP API',
  post: 'HTTP 客户端',
  ws: 'WS 服务端',
  reverse: 'WS 客户端',
}

/** 开关型设置行：标题与说明在左，控件在右。 */
function Row({
  title,
  desc,
  children,
}: {
  title: string
  desc?: string
  children: ReactNode
}) {
  return (
    <div className="flex items-center justify-between gap-4 px-4 py-3">
      <div className="min-w-0">
        <div className="text-body font-medium text-ink-1">{title}</div>
        {desc ? <div className="mt-0.5 text-meta text-ink-3">{desc}</div> : null}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  )
}

/** 输入型设置行：标题一行，控件与帮助文字往下排。 */
function BlockRow({
  title,
  help,
  children,
}: {
  title: string
  help?: string
  children: ReactNode
}) {
  return (
    <div className="flex flex-col gap-1.5 px-4 py-3">
      <div className="text-body font-medium text-ink-1">{title}</div>
      {children}
      {help ? <div className="text-micro text-ink-3">{help}</div> : null}
    </div>
  )
}

/** 一组「标签: 值」只读行，设置页底部那种。 */
function InfoRows({ title, rows }: { title: string; rows: [string, string][] }) {
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <div className="text-body font-medium text-ink-1">{title}</div>
      {rows.map(([label, value]) => (
        <div className="flex items-baseline justify-between gap-3 text-meta" key={label}>
          <span className="shrink-0 text-ink-3">{label}</span>
          <span className="truncate text-ink-2">{value}</span>
        </div>
      ))}
    </div>
  )
}

/** 折叠行：收起时只看地址摘要，点开才编辑。 */
function NodeRow({
  open,
  onToggle,
  summary,
  summaryOff,
  meta,
  switchNode,
  children,
}: {
  open: boolean
  onToggle: () => void
  summary: string
  summaryOff?: boolean
  meta: string
  switchNode?: ReactNode
  children: ReactNode
}) {
  return (
    <div className="rounded-box border border-line">
      <div className="flex items-center gap-3 px-3 py-2.5">
        {switchNode}
        <button
          type="button"
          onClick={onToggle}
          className="flex min-w-0 flex-1 items-baseline justify-between gap-3 text-left outline-none"
        >
          <span className={cn('truncate text-body', summaryOff ? 'text-ink-3' : 'text-ink-1')}>
            {summary}
          </span>
          <span className="shrink-0 text-micro tabular-nums text-ink-3">{meta}</span>
        </button>
        <button
          type="button"
          aria-label={open ? '收起' : '展开'}
          onClick={onToggle}
          className={cn(
            'grid size-6 shrink-0 place-items-center rounded-ctl text-ink-3 outline-none',
            'transition-colors duration-100 hover:bg-surface-2 hover:text-ink-1',
            'focus-visible:ring-2 focus-visible:ring-brand/30',
          )}
        >
          <ChevronDown size={14} className={cn('transition-transform duration-100', open && 'rotate-180')} />
        </button>
      </div>
      {open ? <div className="border-t border-line p-3">{children}</div> : null}
    </div>
  )
}
