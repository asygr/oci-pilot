import { useEffect, useState } from 'react'
import { api, ProxyPool } from '../../api'
import { useApp } from '../../app/store'
import { errMsg } from '../../lib/hooks'
import { ConfirmDialog } from '../../ui/overlay'
import { useToast } from '../../ui/toast'

/** Edit the proxy pool: proxies entered once and handed out to accounts automatically. */
export function ProxyPoolDialog({ open, onClose, onSaved, assignDefault = true }: { open: boolean; assignDefault?: boolean; onClose: () => void; onSaved?: (p: ProxyPool) => void }) {
  const app = useApp()
  const toast = useToast()
  const [pool, setPool] = useState<ProxyPool | null>(null)
  const [text, setText] = useState('')
  const [assign, setAssign] = useState(assignDefault)
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (!open) return
    api
      .getProxyPool()
      .then((p) => {
        setPool(p)
        setText((p.items ?? []).map((i) => i.proxy).join('\n'))
      })
      .catch((e) => toast(errMsg(e), { isErr: true }))
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open])

  const save = async () => {
    setBusy(true)
    try {
      const lines = text.split(/\r?\n/).map((s) => s.trim()).filter(Boolean)
      const res = await api.setProxyPool(lines, assign)
      toast(res.assigned ? `已保存，${res.assigned} 个账号分到了代理` : `已保存，代理池共 ${res.items.length} 个`)
      if (res.assigned) app.reloadAccounts()
      onSaved?.(res)
      onClose()
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  const used = new Map(pool?.items?.map((i) => [i.proxy, i.accounts]) ?? [])
  const without = pool?.accounts_without_proxy ?? 0

  return (
    <ConfirmDialog
      open={open}
      title="代理池"
      description="一行一个。新导入的账号会自动分到用得最少的那个。"
      confirmLabel="保存"
      busy={busy}
      onClose={onClose}
      onConfirm={save}
    >
      <textarea
        rows={6}
        autoFocus
        value={text}
        onChange={(e) => setText(e.target.value)}
        placeholder={'socks5h://user:pass@1.2.3.4:1080\nhttp://5.6.7.8:3128'}
        className="textarea mono"
      />
      {pool && pool.items?.length > 0 && (
        <ul className="mt-2 space-y-0.5 text-[12px] text-ink-3">
          {text
            .split(/\r?\n/)
            .map((s) => s.trim())
            .filter((s) => used.has(s))
            .map((s) => (
              <li key={s} className="mono">
                {s} · {used.get(s)} 个账号在用
              </li>
            ))}
        </ul>
      )}
      {without > 0 && (
        <label className="mt-3 flex cursor-pointer items-center gap-2 text-[13px]">
          <input type="checkbox" checked={assign} onChange={(e) => setAssign(e.target.checked)} />
          给还没有代理的 {without} 个账号分配
        </label>
      )}
    </ConfirmDialog>
  )
}
