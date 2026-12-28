import { useState } from 'react'
import { Ban, Bot, Check, CircleCheck, CircleX, Clock, Copy, LoaderCircle, Plug, X } from 'lucide-react'
import { AiAccess, api } from '../../api'
import { fmtAgo, fmtTime } from '../../lib/format'
import { copyText, errMsg, useAsync, useInterval } from '../../lib/hooks'
import { PANEL_URL } from '../../lib/panel'
import { ErrorBanner, PageHeader, Section, Tabs } from '../../ui/bits'
import { ConfirmDialog } from '../../ui/overlay'
import { useToast } from '../../ui/toast'

type Client = 'claude' | 'codex' | 'other'
type Row = AiAccess['log'][number]

const URL_MCP = `${PANEL_URL}/api/mcp`
const CLIENT = { claude: 'Claude Code', codex: 'Codex', other: '其他 AI' }

const setup = (c: Client, token: string) =>
  c === 'claude'
    ? `claude mcp add --scope user --transport http oci-pilot ${URL_MCP} --header "Authorization: Bearer ${token}"`
    : c === 'codex'
      ? `[mcp_servers.oci-pilot]\nurl = "${URL_MCP}"\nhttp_headers = { Authorization = "Bearer ${token}" }\ntool_timeout_sec = 120`
      : `地址：${URL_MCP}\n请求头：Authorization: Bearer ${token}`

/** Cannot be undone. */
const GONE = new Set(['terminate_instance', 'delete_boot_volume', 'reinstall_system'])

const STATUS: Record<Row['status'], { icon: typeof Check; text: string; cls: string }> = {
  waiting: { icon: Clock, text: '等你批准', cls: 'text-warn' },
  running: { icon: LoaderCircle, text: '执行中', cls: 'text-ink-2' },
  done: { icon: CircleCheck, text: '已完成', cls: 'text-good' },
  failed: { icon: CircleX, text: '失败', cls: 'text-bad' },
  rejected: { icon: Ban, text: '已拒绝', cls: 'text-ink-3' },
  expired: { icon: Clock, text: '已失效', cls: 'text-ink-3' },
}

function State({ status }: { status: Row['status'] }) {
  const { icon: Icon, text, cls } = STATUS[status]
  return (
    <span className="inline-flex items-center gap-1.5 whitespace-nowrap text-[12px] text-ink-2">
      <Icon className={`h-3.5 w-3.5 ${cls} ${status === 'running' ? 'animate-spin' : ''}`} /> {text}
    </span>
  )
}

const Code = ({ children }: { children: string }) => (
  <pre className="mono mt-2 max-h-60 overflow-auto whitespace-pre-wrap break-all rounded-md bg-surface-2 px-3 py-2 text-[12px]">{children}</pre>
)

export function AiPage() {
  const toast = useToast()
  const { data, error, loading, reload } = useAsync(() => api.getAi(), [])
  useInterval(() => reload(true), 4000)

  const [client, setClient] = useState<Client>('claude')
  const [canAct, setCanAct] = useState(true)
  const [freeExec, setFreeExec] = useState(false)
  const [made, setMade] = useState<{ id: string; client: Client; token: string } | null>(null)
  const [drop, setDrop] = useState<{ id: string; name: string } | null>(null)
  const [busy, setBusy] = useState(false)

  const run = async (fn: () => Promise<unknown>, ok?: string) => {
    setBusy(true)
    try {
      await fn()
      if (ok) toast(ok)
      reload(true)
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  const connect = () =>
    run(async () => {
      const r = await api.createAiToken({ name: CLIENT[client], can_act: canAct, free_exec: canAct && freeExec })
      setMade({ id: r.id, client, token: r.token })
    })

  const log = data?.log ?? []
  const waiting = log.filter((e) => e.status === 'waiting')
  const past = log.filter((e) => e.status !== 'waiting')
  const tokens = data?.tokens ?? []
  const shown = made?.client === client ? made : null
  const linked = shown && tokens.some((t) => t.id === shown.id && t.last_used_at)

  return (
    <>
      <PageHeader icon={Bot} title="AI 接入" description="把面板接到你电脑上的 Claude Code 或 Codex，然后直接用一句话查机器、抢机、换 IP。" />
      {error && <ErrorBanner error={error} onRetry={() => reload()} />}

      <div className="space-y-4">
        {waiting.length > 0 && (
          <Section title={`等你批准（${waiting.length}）`} pad={false}>
            <ul className="divide-y divide-line">
              {waiting.map((e) => (
                <li key={e.id} className="flex flex-wrap items-start justify-between gap-3 px-5 py-4">
                  <div className="min-w-0 flex-1">
                    <p className="font-medium">{e.title}</p>
                    {e.command && <Code>{e.command}</Code>}
                    <p className="mt-1 text-[13px] text-warn">{e.reasons.join('；')}</p>
                    <p className="mt-1 text-[12px] text-ink-3">
                      {e.by} · {fmtAgo(e.at)} · {data?.valid_min} 分钟内有效
                    </p>
                  </div>
                  <div className="flex gap-2">
                    <button className="btn btn-sm" disabled={busy} onClick={() => run(() => api.settleAiRequest(e.id, false), '已拒绝')}>
                      <X /> 拒绝
                    </button>
                    <button className={`btn btn-sm ${GONE.has(e.tool) ? 'btn-danger' : 'btn-primary'}`} disabled={busy} onClick={() => run(() => api.settleAiRequest(e.id, true), '已批准，正在执行')}>
                      <Check /> 批准
                    </button>
                  </div>
                </li>
              ))}
            </ul>
          </Section>
        )}

        <Section title="接入">
          <Tabs<Client> tabs={(['claude', 'codex', 'other'] as const).map((id) => ({ id, label: CLIENT[id] }))} value={client} onChange={setClient} />
          {shown ? (
            <>
              <p className="text-[13px] text-ink-2">
                {client === 'claude' && '在你电脑的终端里执行这条命令，然后重新打开 Claude Code。'}
                {client === 'codex' && '把这段加到你电脑的 ~/.codex/config.toml 末尾（Windows 是 %USERPROFILE%\\.codex\\config.toml），然后重新打开 Codex。'}
                {client === 'other' && '在支持 MCP（Streamable HTTP）的 AI 工具里填这个地址和请求头。'}
              </p>
              <Code>{setup(client, shown.token)}</Code>
              <div className="mt-3 flex flex-wrap items-center justify-between gap-3">
                <span className="inline-flex items-center gap-1.5 text-[12px] text-ink-3">
                  {linked ? (
                    <>
                      <CircleCheck className="h-3.5 w-3.5 text-good" /> 已连上，可以对 AI 说「看看我的甲骨文账号有什么要处理的」
                    </>
                  ) : (
                    '里面有令牌，只显示这一次，不要发给别人。'
                  )}
                </span>
                <div className="flex gap-2">
                  <button className="btn" onClick={() => setMade(null)}>
                    完成
                  </button>
                  <button className="btn btn-primary" onClick={() => copyText(setup(client, shown.token)).then(() => toast('已复制'))}>
                    <Copy /> 复制
                  </button>
                </div>
              </div>
            </>
          ) : (
            <>
              <div className="space-y-2.5 text-[13px]">
                <label className="flex items-start gap-2.5">
                  <input type="checkbox" className="mt-0.5" checked={canAct} onChange={(e) => setCanAct(e.target.checked)} />
                  <span>
                    允许操作
                    <span className="block text-[12px] text-ink-3">开关机、免费额度内的开机和抢机、换 IP 等直接执行。删除、重装和可能花钱的操作，每次都要你在这里批准。不勾选就只能查看。</span>
                  </span>
                </label>
                <label className={`flex items-start gap-2.5 ${canAct ? '' : 'opacity-50'}`}>
                  <input type="checkbox" className="mt-0.5" checked={canAct && freeExec} disabled={!canAct} onChange={(e) => setFreeExec(e.target.checked)} />
                  <span>
                    在机器上执行命令时不用每次批准
                    <span className="block text-[12px] text-ink-3">AI 会以 root 身份直接执行，适合让它排查问题；不放心就不要勾选。</span>
                  </span>
                </label>
              </div>
              <div className="mt-4 flex flex-wrap items-center justify-between gap-3">
                <span className="text-[12px] text-ink-3">AI 看不到私钥、面板密码和账号凭据。</span>
                <button className="btn btn-primary" disabled={busy} onClick={connect}>
                  <Plug /> 生成接入{client === 'claude' ? '命令' : '配置'}
                </button>
              </div>
            </>
          )}
        </Section>

        {tokens.length > 0 && (
          <Section title="已接入" pad={false}>
            <table className="tbl">
              <tbody>
                {tokens.map((t) => (
                  <tr key={t.id}>
                    <td className="font-medium">{t.name}</td>
                    <td className="text-[12px] text-ink-2">{t.can_act ? (t.free_exec ? '可以操作，执行命令不用批准' : '可以操作') : '只能查看'}</td>
                    <td className="text-[12px] text-ink-3">{t.last_used_at ? `最近使用 ${fmtAgo(t.last_used_at)}` : `还没用过，${fmtTime(t.created_at)} 生成`}</td>
                    <td className="w-px text-right">
                      <button className="btn btn-sm btn-danger-ghost" onClick={() => setDrop(t)}>
                        断开
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </Section>
        )}

        <Section title="AI 做过什么" pad={false}>
          {past.length === 0 ? (
            <p className="px-4 py-6 text-center text-[13px] text-ink-3">{loading && !data ? '正在加载' : '还没有记录。AI 的每一次操作都会记在这里，只是查看不记。'}</p>
          ) : (
            <table className="tbl">
              <tbody>
                {past.map((e) => (
                  <tr key={e.id}>
                    <td>
                      <span>{e.title}</span>
                      {e.error && <span className="mt-0.5 block text-[12px] text-bad">{e.error}</span>}
                      {e.command && (
                        <details className="mt-1 text-[12px] text-ink-3">
                          <summary className="cursor-pointer">命令{e.output ? '和输出' : ''}</summary>
                          <Code>{e.output ? `$ ${e.command}\n${e.output}` : e.command}</Code>
                        </details>
                      )}
                    </td>
                    <td className="w-px">
                      <State status={e.status} />
                    </td>
                    <td className="w-px whitespace-nowrap text-right text-[12px] text-ink-3">
                      {e.by} · {fmtAgo(e.at)}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </Section>
      </div>

      <ConfirmDialog
        open={Boolean(drop)}
        title={`断开「${drop?.name ?? ''}」？`}
        description="它马上不能再访问面板，还在等批准的请求也会作废。"
        confirmLabel="断开"
        tone="danger"
        busy={busy}
        onClose={() => setDrop(null)}
        onConfirm={() => {
          const t = drop
          if (!t) return
          run(() => api.deleteAiToken(t.id), '已断开').then(() => {
            setDrop(null)
            if (made?.id === t.id) setMade(null)
          })
        }}
      />
    </>
  )
}
