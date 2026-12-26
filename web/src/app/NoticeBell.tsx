import { useEffect, useRef, useState } from 'react'
import { AlertTriangle, Bell, CheckCircle2, Info, XCircle } from 'lucide-react'
import { api, Notice } from '../api'
import { fmtAgo } from '../lib/format'
import { asArray, errMsg, useAsync, useInterval } from '../lib/hooks'
import { href } from '../lib/router'
import { useToast } from '../ui/toast'

const LEVEL = {
  bad: { icon: XCircle, tone: 'text-bad', label: '失败' },
  warn: { icon: AlertTriangle, tone: 'text-warn', label: '注意' },
  good: { icon: CheckCircle2, tone: 'text-good', label: '完成' },
  info: { icon: Info, tone: 'text-accent', label: '消息' },
}

/** Everything the panel reported, whether or not a push channel took it. */
export function NoticeBell() {
  const toast = useToast()
  const [open, setOpen] = useState(false)
  const box = useRef<HTMLDivElement>(null)
  const { data, reload } = useAsync(() => api.listNotices().catch(() => null), [])
  useInterval(() => reload(true), 20000)
  const items = asArray(data?.items)
  const unread = data?.unread ?? 0

  useEffect(() => {
    if (!open) return
    const onDown = (e: MouseEvent) => !box.current?.contains(e.target as Node) && setOpen(false)
    const onKey = (e: KeyboardEvent) => e.key === 'Escape' && setOpen(false)
    document.addEventListener('mousedown', onDown)
    window.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('mousedown', onDown)
      window.removeEventListener('keydown', onKey)
    }
  }, [open])

  const act = (p: Promise<unknown>) => p.then(() => reload(true)).catch((e) => toast(errMsg(e), { isErr: true }))
  const pick = (n: Notice) => {
    setOpen(false)
    if (!n.read) act(api.readNotices([n.id]))
  }

  return (
    <div ref={box} className="relative">
      <button
        type="button"
        className="btn btn-ghost btn-icon btn-sm relative"
        title="消息"
        aria-label={unread ? `消息，${unread} 条未读` : '消息'}
        aria-expanded={open}
        onClick={() => {
          setOpen((v) => !v)
          reload(true)
        }}
      >
        <Bell />
        {unread > 0 && (
          <span className="absolute -top-1 -right-1 flex h-4 min-w-4 items-center justify-center rounded-full bg-accent px-1 text-[10px] font-semibold leading-none text-[var(--accent-ink)]">
            {unread > 99 ? '99+' : unread}
          </span>
        )}
      </button>
      {open && (
        <div
          role="dialog"
          aria-label="消息"
          className="anim-pop fixed inset-x-3 top-14 z-50 overflow-hidden rounded-[12px] border border-line bg-raised sm:absolute sm:inset-x-auto sm:top-auto sm:right-0 sm:mt-1.5 sm:w-[400px]"
          style={{ boxShadow: 'var(--shadow-pop)' }}
        >
          <div className="flex items-center justify-between border-b border-line px-3.5 py-2.5">
            <span className="font-display text-[15px] font-semibold">消息</span>
            <span className="flex items-center gap-1">
              <button type="button" className="btn btn-ghost btn-sm" disabled={!unread} onClick={() => act(api.readNotices())}>
                全部已读
              </button>
              <button type="button" className="btn btn-ghost btn-sm" disabled={!items.length} onClick={() => act(api.clearNotices())}>
                清空
              </button>
            </span>
          </div>
          {items.length === 0 ? (
            <p className="px-4 py-10 text-center text-ink-3">还没有消息。抢机、重装、停机、换 IP 的结果都会出现在这里。</p>
          ) : (
            <ul className="max-h-[min(460px,70vh)] overflow-y-auto">
              {items.slice(0, 100).map((n) => {
                const l = LEVEL[n.level] ?? LEVEL.info
                const Icon = l.icon
                const body = (
                  <>
                    <Icon className={`mt-0.5 h-4 w-4 flex-none ${l.tone}`} aria-label={l.label} />
                    <span className="min-w-0 flex-1">
                      <span className="flex items-baseline justify-between gap-2">
                        <span className={`min-w-0 break-words ${n.read ? 'text-ink-2' : 'font-semibold text-ink'}`}>{n.title}</span>
                        <span className="flex-none text-[11px] text-ink-3">{fmtAgo(n.at)}</span>
                      </span>
                      <span className="mt-0.5 line-clamp-3 block text-[12px] break-words whitespace-pre-line text-ink-3">{n.body.replace(/`/g, '')}</span>
                      {n.failed?.length > 0 && <span className="mt-0.5 block text-[12px] break-words text-warn">推送失败：{n.failed.join('；')}</span>}
                    </span>
                  </>
                )
                const cls = 'flex w-full items-start gap-2.5 px-3.5 py-2.5 text-left hover:bg-surface-3'
                return (
                  <li key={n.id} className="border-b border-line last:border-b-0">
                    {n.link ? (
                      <a href={href(n.link)} className={cls} onClick={() => pick(n)}>
                        {body}
                      </a>
                    ) : (
                      <button type="button" className={cls} onClick={() => !n.read && act(api.readNotices([n.id]))}>
                        {body}
                      </button>
                    )}
                  </li>
                )
              })}
            </ul>
          )}
          <a href={href('/settings/notifications')} onClick={() => setOpen(false)} className="flex h-9 items-center justify-center border-t border-line bg-surface-2 text-[12px] font-medium text-accent hover:bg-surface-3">
            推送到手机
          </a>
        </div>
      )}
    </div>
  )
}
