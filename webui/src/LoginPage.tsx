// 登录页：按 QQNT 登录窗的真实布局复刻。
//
// QQ 的登录窗有两个视图：
//   1. 选择账号登录 —— 大头像一排，点选后按「登录」走快速登录；
//   2. 登录面板 —— 左栏账密（账号可从历史里下拉选），右栏扫码，双栏同屏。
// 有历史账号时先给视图 1，「其他登录方式 / +」进视图 2，左上角返回箭头回去。
//
// 二维码内容由后端经事件流推来，这里只负责画成图；过期倒计时按 `expire_at`
// 算，到点就让用户点「刷新」。登录成功由 App 切界面。

import { useEffect, useMemo, useRef, useState } from 'react'
import QRCode from 'qrcode'
import { api } from './api'
import { userAvatar, userAvatarFallback } from './avatar'
import type { AvatarSize } from './avatar'
import type { LoginAccount, LoginSnapshot } from './types'

// ---- 内联矢量图标 ----
// QQ 登录窗里的图标都是矢量图形，这里一律用 SVG，不用字符或表情符号。
// 颜色走 currentColor，跟着主题令牌走。

interface IconProps {
  size?: number
  className?: string
}

/** 返回箭头 */
function IconBack({ size = 18, className }: IconProps) {
  return (
    <svg
      className={className}
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M15 5 8 12l7 7" />
    </svg>
  )
}

/** 对勾（头像徽章） */
function IconCheck({ size = 13, className }: IconProps) {
  return (
    <svg
      className={className}
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="3"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M4 12.5 9.5 18 20 6.5" />
    </svg>
  )
}

/** 加号（添加账号） */
function IconPlus({ size = 26, className }: IconProps) {
  return (
    <svg
      className={className}
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      aria-hidden="true"
    >
      <path d="M12 5v14M5 12h14" />
    </svg>
  )
}

/** 密码框的锁 */
function IconLock({ size = 16, className }: IconProps) {
  return (
    <svg
      className={className}
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.7"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <rect x="4.5" y="10.5" width="15" height="10" rx="2.5" />
      <path d="M8 10.5V7.5a4 4 0 0 1 8 0v3" />
    </svg>
  )
}

/** 下拉箭头（历史账号） */
function IconChevronDown({ size = 12, className }: IconProps) {
  return (
    <svg
      className={className}
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="m6 9 6 6 6-6" />
    </svg>
  )
}

/** QQ 企鹅：登录窗右栏的品牌图形，多色矢量，深浅主题下都能看 */
function IconPenguin({ size = 44, className }: IconProps) {
  return (
    <svg
      className={className}
      width={size}
      height={size}
      viewBox="0 0 64 64"
      aria-hidden="true"
    >
      <ellipse cx="32" cy="37" rx="19" ry="22" fill="#12b7f5" />
      <ellipse cx="32" cy="43" rx="11" ry="15" fill="#ffffff" />
      <ellipse cx="24.5" cy="26" rx="5" ry="6.2" fill="#ffffff" />
      <ellipse cx="39.5" cy="26" rx="5" ry="6.2" fill="#ffffff" />
      <circle cx="24.5" cy="26.6" r="2.4" fill="#1f1f1f" />
      <circle cx="39.5" cy="26.6" r="2.4" fill="#1f1f1f" />
      <path
        d="M32 31.6c2.6 0 4.4 1.4 4.4 3 0 1.7-2 3.2-4.4 3.2s-4.4-1.5-4.4-3.2c0-1.6 1.8-3 4.4-3Z"
        fill="#ffb400"
      />
      <path
        d="M14.4 43.2c5 3 11 4.6 17.6 4.6s12.6-1.6 17.6-4.6"
        stroke="#ff5a5f"
        strokeWidth="3.4"
        strokeLinecap="round"
        fill="none"
      />
    </svg>
  )
}

/**
 * 账号头像：拿 QQ 号拼 qlogo 地址取真头像，取不到才退回昵称首字。
 *
 * 每个头像自己记着失败了几次：0 主接口、1 备用接口、2 认输用首字。换号时重来。
 */
function AccountAvatar({
  uin,
  nickname,
  size = 140,
}: {
  uin: number
  nickname: string
  size?: AvatarSize
}) {
  const [stage, setStage] = useState(0)
  useEffect(() => {
    setStage(0)
  }, [uin])

  const source =
    uin > 0 && stage <= 1
      ? stage === 0
        ? userAvatar(uin, size)
        : userAvatarFallback(uin, size)
      : ''
  if (!source) return <>{(nickname.slice(0, 1) || 'N').toUpperCase()}</>
  return (
    <img
      className="avatar-img"
      src={source}
      alt=""
      onError={() => setStage((current) => current + 1)}
    />
  )
}

interface Props {
  login: LoginSnapshot
  busy: boolean
  error: string
  onRefresh: () => void
  /** 退出到口令页：清掉本地口令、回到门禁页 */
  onLock: () => void
}

export default function LoginPage({ login, busy, error, onRefresh, onLock }: Props) {
  // 用户有没有手动切过视图：没动过的话，账号列表一到就默认进选择页
  const touched = useRef(false)
  // null = 还没定：视图要等账号列表回来再定，否则先画双栏再切成选号页会闪一下
  const [view, setView] = useState<'home' | 'panel' | null>(null)
  const [accounts, setAccounts] = useState<LoginAccount[]>([])
  const [selected, setSelected] = useState<number | null>(null)
  const [image, setImage] = useState('')
  // 当前秒级时刻：倒计时和「是否过期」都拿它现算
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000))
  const [localError, setLocalError] = useState('')
  const [autoBusy, setAutoBusy] = useState(false)
  const [quickUin, setQuickUin] = useState<number | null>(null)
  const [passwordBusy, setPasswordBusy] = useState(false)
  const [formUin, setFormUin] = useState('')
  const [formPassword, setFormPassword] = useState('')
  const [pickerOpen, setPickerOpen] = useState(false)

  // ---- 账号列表：进页面拉一次，之后每 5 秒重拉 ----
  // 后端可能在启动后才扫到本地账号（QQ 客户端晚开、账号目录晚落盘），
  // 列表不能只拉一次，不然人停在选号页，新账号永远刷不出来
  useEffect(() => {
    let alive = true
    const pull = async () => {
      try {
        const list = await api.loginAccounts()
        if (!alive) return
        setAccounts(list)
        // 只有视图还没定时才代选：用户点过「其他登录方式」就不抢
        if (!touched.current) setView((current) => (current === null ? (list.length > 0 ? 'home' : 'panel') : current))
      } catch {
        // 拉不到不影响扫码登录：第一次没拉到就先给扫码面板，别拿它打断主流程
        if (alive && !touched.current) setView((current) => current ?? 'panel')
      }
    }
    void pull()
    const timer = window.setInterval(pull, 5000)
    return () => {
      alive = false
      window.clearInterval(timer)
    }
  }, [])

  // 默认选中项：后端说当前是哪个号就选它，否则落到第一个历史账号
  // （QQ 的选择账号页一进来就有一个号是选中态，不然自动登录和登录按钮都没落点）
  useEffect(() => {
    if (selected !== null || accounts.length === 0) return
    const uin = login.account?.uin
    const hit = uin !== undefined && accounts.some((item) => item.uin === uin)
    const pick = hit ? (uin as number) : accounts[0].uin
    setSelected(pick)
    setFormUin(String(pick))
  }, [accounts, login.account, selected])

  // 内容变了才重新编码；深色下 QQ 的码是彩色点阵，浅色下用品牌蓝
  useEffect(() => {
    let alive = true
    // 二维码被清空时先留着上一张图：刷新时后端会先清码再推新的，
    // 空窗只有一两百毫秒，第一帧就抹掉会每换一张闪一下骨架屏
    if (!login.qrcode) return
    const dark = window.matchMedia('(prefers-color-scheme: dark)').matches
    QRCode.toDataURL(login.qrcode, {
      margin: 1,
      width: 400,
      errorCorrectionLevel: 'M',
      color: { dark: dark ? '#3d8bff' : '#0099ff', light: '#00000000' },
    })
      .then((url) => {
        if (alive) setImage(url)
      })
      .catch(() => {
        if (alive) setImage('')
      })
    return () => {
      alive = false
    }
  }, [login.qrcode])

  // 码一直没来（客户端没推、请求也失败）才退回占位：等一小会儿，
  // 既不在换码的空窗里闪一下，也不会让过期的图一直挂着
  useEffect(() => {
    if (login.qrcode || !image) return
    const timer = window.setTimeout(() => setImage(''), 1200)
    return () => window.clearTimeout(timer)
  }, [login.qrcode, image])

  // 每秒走一格时钟
  useEffect(() => {
    const timer = window.setInterval(() => setNowSec(Math.floor(Date.now() / 1000)), 1000)
    return () => window.clearInterval(timer)
  }, [])

  const current = useMemo(
    () => accounts.find((item) => item.uin === selected) ?? null,
    [accounts, selected],
  )

  // 输入框里那个小头像跟着手输的号码走，不要求号码在历史列表里
  const formAccount = accounts.find((item) => String(item.uin) === formUin) ?? null

  // 剩余秒数现算，不存 state：存了的话新二维码到达的那一帧还是上一张留下的 0，
  // 会被误判成「已过期」，立刻又去要新码，新码一到又「过期」——来回就是满屏闪
  const left = login.expire_at > 0 ? Math.max(0, login.expire_at - nowSec) : 0
  const expired = login.phase === 'scan' && !!login.qrcode && login.expire_at > 0 && left <= 0
  const masked = expired || !image

  // 切到扫码面板就主动要一次码：不等事件流慢慢推，一进面板就能出码。
  // 记住这次「没码」里请求过没有，避免接口慢的时候连点好几发
  const qrRequested = useRef(false)
  useEffect(() => {
    if (view !== 'panel') {
      qrRequested.current = false
      return
    }
    if (login.qrcode || busy || qrRequested.current) return
    qrRequested.current = true
    onRefresh()
  }, [view, login.qrcode, busy, onRefresh])

  // 过期换码交给后端：它在到期那一刻会自己清码并重新要一张，
  // 前端再补一发只会让两张码挤在一起、反而更闪

  // 扫码提示：QQ 的原文是两行引导语，倒计时挂在下面
  const qrTip = useMemo(() => {
    if (expired) return '二维码已失效'
    if (login.phase === 'scan' && login.qrcode) return '打开手机QQ，点击右上角「+」→「扫一扫」'
    if (login.phase === 'offline') return '已掉线，请重新登录'
    // 后端知道自己在干什么（连客户端、要新码、登录失败…），有话说就照着说
    return login.message || '正在连接客户端…'
  }, [expired, login.phase, login.qrcode, login.message])

  // 错误提示：接口报错或本地校验没过，显示在左栏
  const errorText = error || localError

  const refresh = () => {
    setLocalError('')
    onRefresh()
  }

  const toggleAuto = async (checked: boolean) => {
    if (!current || autoBusy) return
    const uin = current.uin
    setLocalError('')
    setAutoBusy(true)
    // 先按点击后的样子显示，失败再翻回去
    setAccounts((prev) =>
      prev.map((item) => (item.uin === uin ? { ...item, auto_login: checked } : item)),
    )
    try {
      await api.loginAuto(uin, checked)
    } catch (err) {
      setAccounts((prev) =>
        prev.map((item) => (item.uin === uin ? { ...item, auto_login: !checked } : item)),
      )
      setLocalError((err as Error).message)
    } finally {
      setAutoBusy(false)
    }
  }

  const quick = async () => {
    if (quickUin !== null || !current) return
    setLocalError('')
    setQuickUin(current.uin)
    try {
      await api.loginQuick(current.uin)
      // 登录成功后由事件流推 online，App 会自己切主界面
    } catch (err) {
      setLocalError((err as Error).message)
    } finally {
      setQuickUin(null)
    }
  }

  const submitPassword = async () => {
    if (passwordBusy) return
    const uin = Number(formUin.trim())
    if (!Number.isFinite(uin) || uin <= 0) {
      setLocalError('请填写正确的 QQ 号')
      return
    }
    if (!formPassword) {
      setLocalError('请填写密码')
      return
    }
    setLocalError('')
    setPasswordBusy(true)
    try {
      await api.loginPassword(uin, formPassword)
    } catch (err) {
      setLocalError((err as Error).message)
    } finally {
      setPasswordBusy(false)
    }
  }

  const openPanel = () => {
    touched.current = true
    setPickerOpen(false)
    setLocalError('')
    if (selected !== null) setFormUin(String(selected))
    setView('panel')
  }

  const backHome = () => {
    touched.current = true
    setPickerOpen(false)
    setLocalError('')
    setView('home')
  }

  const pickAccount = (account: LoginAccount) => {
    setSelected(account.uin)
    setFormUin(String(account.uin))
    setPickerOpen(false)
  }

  return (
    <div className="login">
      <div className="login-window">
        {/* 窗口顶栏：面板视图左上角是返回箭头；右侧只留「注册账号」。
            最小化 / 关闭属于桌面端窗口按钮，Web 里没有窗口可关，故不放。 */}
        <div className="login-topbar">
          {view === 'panel' ? (
            <button className="login-back" onClick={backHome} title="返回" aria-label="返回">
              <IconBack />
            </button>
          ) : (
            <span className="login-topbar-pad" />
          )}
          <div className="login-topbar-right">
            <button className="login-ghost login-lock" onClick={onLock} title="退回到口令页">
              退出
            </button>
            <span className="login-ghost">注册账号</span>
          </div>
        </div>

        {view === 'home' ? (
          // ---- 视图 1：选择账号登录 ----
          <div className="login-home">
            <h1 className="login-title">选择账号登录</h1>
            <div className="login-roster">
              {accounts.map((account) => (
                <button
                  key={account.uin}
                  className={`login-roster-item${account.uin === selected ? ' picked' : ''}`}
                  title={`${account.nickname || account.uin}（${account.uin}）`}
                  disabled={quickUin !== null}
                  onClick={() => setSelected(account.uin)}
                >
                  <span className="login-roster-avatar">
                    <AccountAvatar uin={account.uin} nickname={account.nickname} />
                    {account.uin === selected && (
                      <span className="login-roster-badge">
                        <IconCheck />
                      </span>
                    )}
                  </span>
                  <span className="login-roster-name">
                    {quickUin === account.uin ? '登录中…' : account.nickname || String(account.uin)}
                  </span>
                </button>
              ))}
              <button
                className="login-roster-add"
                onClick={openPanel}
                title="添加账号"
                aria-label="添加账号"
              >
                <IconPlus />
              </button>
            </div>
            <label
              className={`login-check login-home-auto${current ? '' : ' disabled'}`}
            >
              <input
                type="checkbox"
                checked={!!current?.auto_login}
                disabled={!current || autoBusy}
                onChange={(event) => void toggleAuto(event.target.checked)}
              />
              <span>自动登录</span>
            </label>
            <button
              className="login-submit login-home-submit"
              disabled={selected === null || quickUin !== null}
              onClick={() => void quick()}
            >
              {quickUin !== null ? '登录中…' : '登  录'}
            </button>
            {errorText && <p className="login-status danger">{errorText}</p>}
            <div className="login-links">
              <button className="login-link" onClick={openPanel}>
                其他登录方式
              </button>
              <span className="login-links-sep" />
              <button className="login-link" onClick={openPanel}>
                账号管理
              </button>
            </div>
          </div>
        ) : view === 'panel' ? (
          // ---- 视图 2：左账密 + 右扫码，双栏同屏 ----
          <div className="login-panel">
            <div className="login-pane">
              <div className="login-logo">QQ</div>
              <div className="login-tabs">
                <span className="login-tab active">账密登录</span>
                <span className="login-tabs-sep" />
                <button
                  type="button"
                  className="login-tab"
                  onClick={() => setLocalError('暂不支持手机号登录')}
                >
                  手机号登录
                </button>
              </div>
              <form
                className="login-form"
                onSubmit={(event) => {
                  event.preventDefault()
                  void submitPassword()
                }}
              >
                <div className="login-field">
                  <span className="login-field-avatar">
                    <AccountAvatar
                      uin={Number(formUin) || 0}
                      nickname={formAccount?.nickname ?? ''}
                      size={100}
                    />
                  </span>
                  <input
                    className="login-field-input"
                    type="text"
                    inputMode="numeric"
                    autoComplete="username"
                    placeholder="QQ 号"
                    value={formUin}
                    onChange={(event) => setFormUin(event.target.value.replace(/\D/g, ''))}
                  />
                  {accounts.length > 0 && (
                    <button
                      type="button"
                      className="login-field-drop"
                      onClick={() => setPickerOpen((v) => !v)}
                      title="选择历史账号"
                      aria-label="选择历史账号"
                    >
                      <IconChevronDown />
                    </button>
                  )}
                  {pickerOpen && (
                    <div className="login-picker">
                      {accounts.map((account) => (
                        <button
                          key={account.uin}
                          type="button"
                          className="login-picker-item"
                          onClick={() => pickAccount(account)}
                        >
                          <span className="login-picker-avatar">
                            <AccountAvatar
                              uin={account.uin}
                              nickname={account.nickname}
                              size={100}
                            />
                          </span>
                          <span className="login-picker-name">
                            {account.nickname || String(account.uin)}
                          </span>
                          <span className="login-picker-uin">{account.uin}</span>
                        </button>
                      ))}
                    </div>
                  )}
                </div>
                <div className="login-field">
                  <span className="login-field-lock">
                    <IconLock />
                  </span>
                  <input
                    className="login-field-input"
                    type="password"
                    autoComplete="current-password"
                    placeholder="密码"
                    value={formPassword}
                    onChange={(event) => setFormPassword(event.target.value)}
                  />
                  <button
                    type="button"
                    className="login-find"
                    onClick={() => setLocalError('找回密码请在手机 QQ 上操作')}
                  >
                    找回密码
                  </button>
                </div>
                <div className="login-row">
                  <label
                    className={`login-check${current || formUin ? '' : ' disabled'}`}
                  >
                    <input
                      type="checkbox"
                      checked={!!current?.auto_login}
                      disabled={(!current && !formUin) || autoBusy}
                      onChange={(event) => void toggleAuto(event.target.checked)}
                    />
                    <span>自动登录</span>
                  </label>
                </div>
                <button className="login-submit" type="submit" disabled={passwordBusy}>
                  {passwordBusy ? '登录中…' : '登  录'}
                </button>
                {errorText && <p className="login-status danger">{errorText}</p>}
              </form>
            </div>
            <div className="login-pane login-pane-qr">
              <IconPenguin className="login-penguin" />
              <div className="qr-box">
                {image && <img src={image} alt="登录二维码" />}
                {masked && (
                  <div className={expired ? 'qr-mask expired' : 'qr-mask'}>
                    {expired ? (
                      <>
                        <span className="qr-mask-title">二维码已失效</span>
                        <button className="qr-refresh" onClick={refresh} disabled={busy}>
                          点击刷新
                        </button>
                      </>
                    ) : (
                      // 二维码还没生成：先占一块和二维码同样大的地方，面板不跳；
                      // 后端一直没推（或主动拉失败）时给个手动兜底
                      <>
                        <div className="skel qr-skeleton" />
                        {!login.qrcode && !busy && (
                          <button className="qr-refresh" onClick={refresh}>
                            重新获取
                          </button>
                        )}
                      </>
                    )}
                  </div>
                )}
              </div>
              <p className="login-qr-tip">{qrTip}</p>
              {qrTip === '打开手机QQ，点击右上角「+」→「扫一扫」' && left > 0 && (
                <p className="login-qr-left">{left} 秒后失效</p>
              )}
            </div>
          </div>
        ) : (
          // 账号列表还没回来：窗口先空着，定了视图再画内容，免得刷新时闪一下
          <div className="login-pending" />
        )}
      </div>
    </div>
  )
}
