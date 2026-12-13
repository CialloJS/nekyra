// 总览：一眼看清「账号现在怎么样、机器累不累、端点通不通」。
//
// 布局节奏是「主视觉区 → 一排计数卡 → 连接 1/3 + 端点 2/3 → 运行资源独占一行」：
//   · 主视觉区横跨全宽：大头像 + 昵称 + 登录阶段 —— 页面的视觉主角，像
//     NapCat 把账号卡放在左上第一大块那样，进场先确立「我是谁」；
//   · 一排四张计数卡：图标块 + 标签 + 24px 大值，扫一眼就有数；
//   · 连接状态和端点明细并排，先看「通不通」，再看「配的是什么」；
//   · 运行资源压轴独占一行：仪表需要横向空间，挤在 1/3 里读不出形状。
//
// 形状按数据语义分配，不铺满：
//   · CPU → 核心弧环：一个大环由 N 段短弧组成，一段对应一个核心，
//     占用高的点亮，中心写总占用 —— 一个仪表同时回答「总量多少」和
//     「分布在谁身上」，是这一页独一份的形状；
//   · 有组成的（内存：本进程 + 系统其他 + 空闲）→ 分段条 + 图例；
//   · 二元的（内核通道、反向节点在线）→ 空心描边环；
//   · 纯计数的（好友、群聊）→ 只有数字，不加形状。
//
// 颜色分层只有三档：轨道灰 → 强调色（忙）→ 错误红（≥90%）。
// 没有黄色档：满屏黄要么是误报，要么把真正的警告淹没。
//
// 图标是页面里唯一的彩色锚点：卡片标题一枚强调色小图标，其余全靠明度与描边。

import { useEffect, useState } from 'react'
import type { LucideIcon } from 'lucide-react'
import { Cable, Clock, Cpu, Mail, MessagesSquare, Users, Webhook } from 'lucide-react'
import { api } from '../api'
import type { ConsoleNodes, ConsoleOverview, ConsoleRuntime } from '../types'
import { bytes, clock, duration, phaseLabel, phaseTone } from './format'
import {
  AccountAvatar,
  Alert,
  Card,
  CardHeader,
  CardTitle,
  Chip,
  Reading,
  StatusDot,
  cn,
} from './ui'

export default function Overview({
  data,
  error,
}: {
  data: ConsoleOverview | null
  error: string
}) {
  const [nodes, setNodes] = useState<ConsoleNodes | null>(null)
  const [runtime, setRuntime] = useState<ConsoleRuntime | null>(null)

  // 节点配置不常变：进页面拉一次就够
  useEffect(() => {
    let alive = true
    api
      .consoleNodes()
      .then((value) => {
        if (alive) setNodes(value)
      })
      .catch(() => {
        if (alive) setNodes(null)
      })
    return () => {
      alive = false
    }
  }, [])

  // 实时状态按秒刷：CPU 这类值本来就是波动的，拉稀了反而不像「现在」
  useEffect(() => {
    let alive = true
    const load = () => {
      api
        .consoleRuntime()
        .then((value) => {
          if (alive) setRuntime(value)
        })
        .catch(() => {
          // 拿不到就保持上一帧：总览不该因为一个统计接口失败而报错
        })
    }
    void load()
    const timer = window.setInterval(load, 3000)
    return () => {
      alive = false
      window.clearInterval(timer)
    }
  }, [])

  const onebot = nodes?.onebot
  const http = onebot?.http
  const ws = onebot?.ws
  const posts = onebot?.http_post ?? []
  const reverses = onebot?.reverse_ws ?? []
  const live = runtime?.onebot
  const host = runtime?.host
  const onlineReverse = reverses.filter((node) => live?.reverse[node.url]).length

  // 内存的两段：本进程吃的是我们自己的，剩下的归系统其他进程
  const processMemory = host?.process_memory ?? 0
  const usedMemory = host?.memory_used ?? 0
  const otherMemory = Math.max(0, usedMemory - processMemory)
  const memoryTotal = host?.memory_total ?? 0
  const usedPercent = memoryTotal > 0 ? Math.round((usedMemory / memoryTotal) * 100) : 0

  // CPU：每核一段等长弧，段间留 30% 的间隙，让「一格一核」读得出来
  const cpus = host?.cpus ?? []
  const cpuArcs: Arc[] = cpus.map((value, index) => {
    const span = 100 / cpus.length
    const gap = span * 0.3
    return {
      start: index * span + gap / 2,
      end: (index + 1) * span - gap / 2,
      tone: value >= 90 ? 'err' : value >= 25 ? 'brand' : 'ink',
      tip: `核心 ${index} · ${value}%`,
    }
  })

  // 内存：两段弧按总量取比例。本进程常常只占一丁点，给 1.5 的下限让它始终看得见
  const processArc = memoryTotal > 0 ? Math.max(1.5, (processMemory / memoryTotal) * 100) : 0
  const memoryArcs: Arc[] =
    memoryTotal > 0
      ? [
          {
            start: 0,
            end: processArc,
            tone: 'brand',
            tip: `本进程 · ${bytes(processMemory)}`,
          },
          {
            start: processArc + 1.2,
            end: (usedMemory / memoryTotal) * 100,
            tone: 'ink',
            tip: `系统其他 · ${bytes(otherMemory)}`,
          },
        ]
      : []

  // 最忙的那个核：悬停才看得到的细节，这里直接给一个结论
  const busiest =
    cpus.length > 0 ? cpus.reduce((best, value, index) => (value > cpus[best] ? index : best), 0) : -1

  // 登录阶段：正常时给「什么时候起来的」，出问题才把后端的原因说出来
  const phaseToneValue = phaseTone(data?.phase ?? '')
  const phaseNote = data
    ? phaseToneValue === 'run'
      ? `启动于 ${clock(data.time - data.uptime * 1000)}`
      : data.message
    : undefined

  return (
    <div className="flex min-h-full flex-col gap-5">
      {error ? <Alert tone="err">{error}</Alert> : null}

      {/* ---------- 主视觉区：账号是谁、登录到哪一步 ----------
          页面的视觉主角：大头像 + 昵称（24px，全页最大字号）。身份此前
          只在侧栏出现过，但侧栏是「常驻锚点」，这里才是「开场白」——
          进页面先确立「我是谁、现在什么状态」，再往下看数字。 */}
      <Card className="flex flex-wrap items-center gap-x-6 gap-y-4 p-6">
        {data?.account ? (
          <AccountAvatar uin={data.account.uin} nickname={data.account.nickname} size={64} />
        ) : (
          <span
            aria-hidden
            className="grid size-16 shrink-0 place-items-center rounded-pill bg-surface-3 text-title text-ink-3"
          >
            ?
          </span>
        )}

        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-3">
            <h2 className="truncate text-hero font-semibold text-ink-1">
              {data?.account ? data.account.nickname || String(data.account.uin) : '未登录'}
            </h2>
            <Chip tone={phaseToneValue}>{phaseLabel(data?.phase ?? '')}</Chip>
          </div>
          <p className="mt-1 min-w-0 truncate text-meta tabular-nums text-ink-3">
            {data?.account ? `QQ ${data.self_id || data.account.uin}` : '等待客户端接入'}
            {phaseToneValue !== 'run' && data?.message ? ` · ${data.message}` : ''}
          </p>
        </div>

        {phaseNote ? (
          <span className="shrink-0 text-meta tabular-nums text-ink-3">{phaseNote}</span>
        ) : null}
      </Card>

      {/* ---------- 一排计数卡：图标块 + 标签 + 24px 大值 ---------- */}
      <div className="grid gap-5 sm:grid-cols-2 xl:grid-cols-4">
        <Stat icon={Mail} label="未读消息" value={(data?.unread ?? 0).toLocaleString()} />
        <Stat
          icon={MessagesSquare}
          label="会话"
          value={(data?.chats ?? 0).toLocaleString()}
          note={data?.folded ? `${data.folded} 个折叠` : undefined}
        />
        <Stat
          icon={Users}
          label="好友"
          value={(data?.friends ?? 0).toLocaleString()}
          note={data ? `${data.groups} 个群聊` : undefined}
        />
        <Stat icon={Clock} label="运行时长" value={data ? duration(data.uptime) : '—'} />
      </div>

      {/* ---------- 连接 1/3 + 端点明细 2/3 ---------- */}
      <div className="grid gap-5 lg:grid-cols-3">
        <Card>
          <CardHeader>
            <Title icon={Webhook}>连接</Title>
            <span className="text-micro text-ink-3">实时</span>
          </CardHeader>

          <div className="flex flex-col divide-y divide-line px-5 py-1.5">
            <Line
              dot={runtime ? (runtime.kernel ? 'run' : 'err') : 'idle'}
              label="内核通道"
              value={runtime ? (runtime.kernel ? '已连接' : '未连接') : '—'}
              note={nodes?.qqnt.channel_port ? `端口 ${nodes.qqnt.channel_port}` : undefined}
            />
            <Line
              dot={ws?.enabled ? 'run' : 'idle'}
              label="正向 WebSocket"
              value={live ? `${live.ws_clients} 个客户端` : '—'}
            />
            <Line
              dot={reverses.length === 0 ? 'idle' : onlineReverse > 0 ? 'run' : 'warn'}
              label="反向 WebSocket"
              value={reverses.length === 0 ? '未配置' : `${onlineReverse} / ${reverses.length} 在线`}
            />
            <Line
              dot="idle"
              label="HTTP 请求"
              value={live ? `${live.http_requests.toLocaleString()} 次` : '—'}
            />
            <Line
              dot={live && live.http_post_err > 0 ? 'err' : 'idle'}
              label="HTTP 上报"
              value={live ? `成功 ${live.http_post_ok} · 失败 ${live.http_post_err}` : '—'}
            />
          </div>
        </Card>

        {/* ---------- 端点明细：这里只放配置值，实时状态都在上面那张卡里 ---------- */}
        <Card className="lg:col-span-2">
          <CardHeader>
            <Title icon={Cable}>OneBot 端点</Title>
            {nodes ? (
              <Chip tone={nodes.live ? 'run' : 'warn'}>{nodes.live ? '已就绪' : '待重启生效'}</Chip>
            ) : null}
          </CardHeader>

          <div className="flex flex-col">
            <Row label="HTTP 接口">{http?.enabled ? `${http.host}:${http.port}` : '未开启'}</Row>
            <Row label="WebSocket">{ws?.enabled ? '已开启 · 复用 HTTP 端口' : '未开启'}</Row>
            <Row label="HTTP 上报">
              {posts.length === 0
                ? '未配置'
                : `${posts.filter((item) => item.enabled).length} / ${posts.length} 个目标启用`}
            </Row>
            <Row label="心跳">
              {onebot?.heartbeat_ms ? `${onebot.heartbeat_ms / 1000} 秒` : '关闭'}
            </Row>
            <Row label="上报格式">{onebot?.post_format ?? '—'}</Row>
          </div>

          {/* 反向节点逐条列出：地址是等宽的，状态用空心环，和上面那行呼应 */}
          {reverses.length > 0 ? (
            <div className="flex flex-col border-t border-line">
              {reverses.map((node) => (
                <div className="flex items-center gap-2 px-5 py-2.5" key={node.url}>
                  <StatusDot tone={live?.reverse[node.url] ? 'run' : 'idle'} />
                  <span className="min-w-0 truncate font-mono text-meta text-ink-2">{node.url}</span>
                  <span className="ml-auto shrink-0 text-micro text-ink-3">
                    {live?.reverse[node.url] ? '在线' : '离线'}
                  </span>
                </div>
              ))}
            </div>
          ) : null}
        </Card>
      </div>

      {/* ---------- 运行资源：独占一行，放在最后 ---------- */}
      <Card>
        <CardHeader>
          <Title icon={Cpu}>运行资源</Title>
          <span className="text-micro text-ink-3">每 3 秒刷新</span>
        </CardHeader>

        {/* 凹槽：读数嵌进面板，而不是浮在卡片上。三联板：CPU / 内存 / 进程
            每格是「环 + 右侧读数列」——环固定宽度，剩下的横向空间交给读数，
            不把环摆中间留两片空白。 */}
        <div className="p-5">
          <div className="grid gap-6 rounded-ctl bg-surface-0 p-4 shadow-well md:grid-cols-3">
            {/* CPU：核心弧环 + 核数/最忙核心 */}
            <div className="flex flex-col gap-3">
              <span className="text-meta text-ink-3">CPU 使用率</span>
              <div className="flex flex-1 items-center gap-4">
                <Ring
                  arcs={cpuArcs}
                  center={host ? `${host.cpu}%` : '—'}
                  note={host ? `${host.cores} 核` : '等待数据'}
                />
                <div className="flex min-w-0 flex-1 flex-col gap-2">
                  <KV label="核心数" value={host ? `${host.cores}` : '—'} />
                  <KV
                    label="最忙核心"
                    value={
                      busiest >= 0 && host?.cpus
                        ? `核心 ${busiest} · ${host.cpus[busiest]}%`
                        : '—'
                    }
                  />
                  <KV label="采样间隔" value="3 秒" />
                </div>
              </div>
            </div>

            {/* 内存：同样的弧环，两段弧说清「是谁吃的」 */}
            <div className="flex flex-col gap-3">
              <span className="text-meta text-ink-3">内存使用</span>
              <div className="flex flex-1 items-center gap-4">
                <Ring
                  arcs={memoryArcs}
                  center={host && memoryTotal > 0 ? `${usedPercent}%` : '—'}
                  note={host ? `共 ${bytes(memoryTotal)}` : '等待数据'}
                />
                <div className="flex min-w-0 flex-1 flex-col gap-2">
                  <LegendRow className="bg-brand" label="本进程" value={bytes(processMemory)} />
                  <LegendRow className="bg-ink-3" label="系统其他" value={bytes(otherMemory)} />
                  <LegendRow
                    className="bg-surface-3"
                    label="空闲"
                    value={bytes(Math.max(0, memoryTotal - usedMemory))}
                  />
                </div>
              </div>
            </div>

            {/* 进程：本进程自己的账 */}
            <div className="flex flex-col gap-3">
              <span className="text-meta text-ink-3">运行进程</span>
              <div className="flex flex-1 flex-col justify-center gap-2">
                <KV label="进程号" value={host ? `${host.pid}` : '—'} />
                <KV label="常驻内存" value={host ? bytes(host.process_memory) : '—'} />
                <KV label="虚拟内存" value={host ? bytes(host.process_virtual) : '—'} />
                <KV label="CPU 占用" value={host ? `${host.cpu}%` : '—'} />
              </div>
            </div>
          </div>
        </div>
      </Card>
    </div>
  )
}

/** 环上一段弧：起止都用百分比（整环 = 100），颜色只有三档。 */
type Arc = { start: number; end: number; tone: 'brand' | 'ink' | 'err'; tip: string }

const STROKE: Record<Arc['tone'], string> = {
  brand: 'stroke-brand',
  ink: 'stroke-line-strong',
  err: 'stroke-err',
}

/**
 * 弧环：一个 112px 的环，由若干段弧拼成，整环走完就是 100%。
 *
 * CPU 用「每核一段」，内存用「每类一段」——同一套形状，两种数据都读得懂。
 * 轨道（`surface-3`）始终画满，弧只点亮有值的那部分；段与段之间靠调用方
 * 预留间隙。`pathLength={100}` 让弧长单位直接是百分比，不用算周长。
 */
function Ring({ arcs, center, note }: { arcs: Arc[]; center: string; note: string }) {
  return (
    <div className="relative size-28 shrink-0">
      <svg viewBox="0 0 100 100" className="size-full -rotate-90" aria-hidden>
        <circle cx="50" cy="50" r="42" fill="none" strokeWidth="7" className="stroke-surface-3" />
        {arcs.map((arc, index) => {
          const length = Math.max(0, arc.end - arc.start)
          if (length <= 0) return null
          return (
            <circle
              key={index}
              cx="50"
              cy="50"
              r="42"
              fill="none"
              strokeWidth="7"
              pathLength={100}
              strokeDasharray={`${length} ${100 - length}`}
              strokeDashoffset={-arc.start}
              className={cn('transition-colors duration-300', STROKE[arc.tone])}
            >
              <title>{arc.tip}</title>
            </circle>
          )
        })}
      </svg>

      <div className="absolute inset-0 flex flex-col items-center justify-center gap-0.5">
        <Reading value={center} className="text-hero font-semibold tabular-nums text-ink-1" />
        <span className="max-w-full truncate px-2 text-micro text-ink-3">{note}</span>
      </div>
    </div>
  )
}

/** 卡片标题：一枚强调色小图标 + 标题。图标是全页唯一的彩色锚点。 */
function Title({ icon: Icon, children }: { icon: LucideIcon; children: string }) {
  return (
    <div className="flex items-center gap-2">
      <Icon aria-hidden className="size-4 text-brand" />
      <CardTitle>{children}</CardTitle>
    </div>
  )
}

/** 计数卡：图标块 + 标签 + 24px 大值。 */
function Stat({
  icon: Icon,
  label,
  value,
  note,
}: {
  icon: LucideIcon
  label: string
  value: string
  note?: string
}) {
  return (
    <Card className="flex items-center gap-3.5 p-5">
      <span
        aria-hidden
        className="grid size-11 shrink-0 place-items-center rounded-ctl bg-brand/10 text-brand"
      >
        <Icon className="size-5" />
      </span>
      <div className="flex min-w-0 flex-col gap-0.5">
        <span className="text-micro text-ink-3">{label}</span>
        <div className="flex items-baseline gap-1.5">
          <Reading value={value} className="text-hero font-semibold tabular-nums text-ink-1" />
          {note ? <span className="text-micro text-ink-3">{note}</span> : null}
        </div>
      </div>
    </Card>
  )
}

/** 图例的一行：色块 + 名称 + 右对齐的值。 */
function LegendRow({ className, label, value }: { className: string; label: string; value: string }) {
  return (
    <div className="flex items-baseline gap-2 text-body">
      <span
        aria-hidden
        className={cn('size-2 shrink-0 self-center rounded-[2px]', className)}
      />
      <span className="min-w-0 truncate text-ink-3">{label}</span>
      <span className="ml-auto shrink-0 tabular-nums text-ink-1">{value}</span>
    </div>
  )
}

/** 进程面板里的一行键值。 */
function KV({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex items-baseline justify-between gap-2 text-body">
      <span className="text-ink-3">{label}</span>
      <span className="tabular-nums text-ink-1">{value}</span>
    </div>
  )
}

/** 连接卡里的一行：空心环 + 名称 + 右对齐的值。 */
function Line({
  dot,
  label,
  value,
  note,
}: {
  dot: 'run' | 'warn' | 'err' | 'idle'
  label: string
  value: string
  note?: string
}) {
  return (
    <div className="flex items-center gap-2 py-2.5">
      <StatusDot tone={dot} />
      <span className="min-w-0 truncate text-body text-ink-1">{label}</span>
      <span className="ml-auto flex shrink-0 items-baseline gap-1.5">
        <Reading value={value} className="text-meta tabular-nums text-ink-2" />
        {note ? <span className="text-micro text-ink-3">{note}</span> : null}
      </span>
    </div>
  )
}

/** 端点表的一行：左标签、右值。 */
function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-4 border-b border-line px-5 py-3 last:border-b-0">
      <span className="shrink-0 text-meta text-ink-3">{label}</span>
      <span className="min-w-0 truncate text-body text-ink-1">{children}</span>
    </div>
  )
}
