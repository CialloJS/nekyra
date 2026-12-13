// 口令门禁：没有口令、或者口令不对时先挡在这里，验证通过才放行到 QQ 登录页 / 主界面。
//
// 后端只拿口令挡 /api，页面本身是公开的（否则浏览器连首页都进不来），
// 所以「先验口令再进」这一层只能由前端做：先存下口令，拿一个接口试一下，
// 通了才算过。

import { useState } from 'react'
import { api, clearToken, setToken } from './api'

export default function TokenPage({ onPass }: { onPass: () => void }) {
  const [value, setValue] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  const submit = async (event: React.FormEvent) => {
    event.preventDefault()
    const trimmed = value.trim()
    if (!trimmed || busy) return
    setBusy(true)
    setError('')
    // 先存下再试：request 是从本地读口令拼头的
    setToken(trimmed)
    try {
      // 挑最轻的一个接口试：能通说明这串口令是对的
      await api.session()
      onPass()
    } catch (err) {
      // 不对就立刻抹掉，免得下次刷新还带着一串错口令空转
      clearToken()
      setError((err as Error).message || '口令不对')
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="gate">
      <form className="gate-card" onSubmit={submit}>
        <div className="gate-logo">N</div>
        <h1 className="gate-title">Nekyra</h1>
        <p className="gate-hint">请输入访问口令</p>
        <input
          className="gate-input"
          type="password"
          value={value}
          autoFocus
          placeholder="访问口令"
          spellCheck={false}
          onChange={(event) => setValue(event.target.value)}
        />
        {error ? <div className="gate-error">{error}</div> : null}
        <button className="gate-submit" type="submit" disabled={busy || !value.trim()}>
          {busy ? '验证中…' : '进入'}
        </button>
        <p className="gate-foot">口令写在配置文件的 [webui] token 里</p>
      </form>
    </div>
  )
}
