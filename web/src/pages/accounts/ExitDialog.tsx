import { ReactNode, useEffect, useState } from 'react'
import { Cpu, Globe, Save, TriangleAlert } from 'lucide-react'
import { AccountSummary, AgentView, api, FleetInstance, ProxyPool } from '../../api'
import { useApp } from '../../app/store'
import { STATE_LABEL } from '../../lib/format'
import { asArray, errMsg } from '../../lib/hooks'
import { Badge } from '../../ui/bits'
import { Dialog } from '../../ui/overlay'
import { useToast } from '../../ui/toast'
import { useRemoteActions } from '../instances/RemoteActions'
import { ProxyPoolDialog } from './ProxyPoolDialog'

const proxyHost = (p: string) => p.replace(/^\w+:\/\//, '').replace(/^.*@/, '')

/** Where this account's API requests leave from right now. */
export function exitOf(a: AccountSummary) {
  const chosen = Boolean(a.use_agent_proxy && a.exit_via)
  if (a.use_agent_proxy && a.agent_online_ip)
    return { via: 'agent' as const, text: a.exit_name || a.agent_online_ip, sub: a.exit_name ? a.agent_online_ip : '本账号的机器', warn: a.exit_fallback ? '指定的机器离线，暂用这台' : '' }
  const warn = chosen ? '指定的机器离线' : ''
  if (a.proxy) return { via: 'proxy' as const, text: '代理', sub: proxyHost(a.proxy), warn }
  return { via: 'direct' as const, text: '面板直连', sub: '用面板自己的 IP', warn }
}

/** The exit of one account, always visible; click to change it. */
export function ExitCell({ account, onEdit }: { account: AccountSummary; onEdit: () => void }) {
  const e = exitOf(account)
  return (
    <button type="button" className="group block max-w-[98px] text-left" onClick={onEdit} title={`${e.text} · ${e.warn || e.sub}，点击设置`}>
      <span className="block">
        <span className={`block truncate text-[13px] group-hover:text-accent group-hover:underline ${e.via === 'direct' ? 'text-ink-2' : 'text-ink'}`}>{e.text}</span>
        {e.warn ? (
          <span className="flex items-center gap-1 text-[11px] text-warn">
            <TriangleAlert className="h-3 w-3 flex-none" /> {e.warn}
          </span>
        ) : (
          <span className="block truncate text-[11px] text-ink-3">{e.sub}</span>
        )}
      </span>
    </button>
  )
}

const isOn = (g: AgentView, i: FleetInstance) => {
  const id = g.instance_id || g.metrics?.instance_id
  return id ? id === i.id : Boolean(i.public_ip) && g.metrics?.public_ip === i.public_ip
}

function Choice({ checked, onSelect, disabled, title, sub, right }: { checked: boolean; onSelect: () => void; disabled?: boolean; title: ReactNode; sub?: ReactNode; right?: ReactNode }) {
  return (
    <div className={`flex items-center gap-3 rounded-lg border px-3 py-2.5 ${checked ? 'border-accent bg-accent-soft' : 'border-line'}`}>
      <label className={`flex min-w-0 flex-1 items-start gap-2.5 ${disabled ? '' : 'cursor-pointer'}`}>
        <input type="radio" name="exit" className="mt-1" checked={checked} disabled={disabled} onChange={onSelect} />
        <span className="min-w-0">
          <span className={`block font-medium ${disabled ? 'text-ink-2' : ''}`}>{title}</span>
          {sub && <span className="block text-[12px] text-ink-3">{sub}</span>}
        </span>
      </label>
      {right}
    </div>
  )
}

/** Choose where an account's API requests leave from: one of its own machines, a proxy, or the panel. */
export function ExitDialog({ account, onClose }: { account: AccountSummary | null; onClose: () => void }) {
  const app = useApp()
  const toast = useToast()
  const remote = useRemoteActions()
  /** 'auto' | 'proxy' | 'direct' | the machine */
  const [pick, setPick] = useState('auto')
  const [proxy, setProxy] = useState('')
  const [fromPool, setFromPool] = useState(false)
  const [machines, setMachines] = useState<FleetInstance[] | null>(null)
  const [nodes, setNodes] = useState<AgentView[]>([])
  const [failed, setFailed] = useState('')
  const [pool, setPool] = useState<ProxyPool | null>(null)
  const [poolOpen, setPoolOpen] = useState(false)
  const [busy, setBusy] = useState(false)
  const id = account?.id

  useEffect(() => {
    if (!account) return
    setPick(account.use_agent_proxy ? account.exit_via || 'auto' : account.proxy ? 'proxy' : 'direct')
    setProxy(account.proxy ?? '')
    setFromPool(false)
    setMachines(null)
    setFailed('')
    let live = true
    Promise.all([api.fleetInstancesWithErrors(), api.listAgents()])
      .then(([r, gs]) => {
        if (!live) return
        // Say so when the machines could not be read, rather than "none".
        setFailed(asArray(r.errors).filter((e) => e.account_id === account.id).map((e) => `${e.region} ${e.error}`).join('；'))
        setMachines(asArray(r.items).filter((i) => i.account_id === account.id && !i.lifecycle_state.startsWith('TERMINAT')))
        setNodes(asArray(gs).filter((g) => g.account_id === account.id))
      })
      .catch((e) => live && (setMachines([]), setFailed(errMsg(e))))
    api.getProxyPool().then((p) => live && setPool({ ...p, items: asArray(p.items) }), () => live && setPool(null))
    return () => {
      live = false
    }
    // Only when another account is opened: the list refreshing must not undo a choice.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [id])

  const list = machines ?? []
  const others = nodes.filter((g) => !list.some((i) => isOn(g, i)))
  const online = nodes.filter((g) => g.online).length
  const poolSize = pool?.items.length ?? 0
  const known = ['auto', 'proxy', 'direct'].includes(pick) || list.some((i) => i.id === pick) || others.some((g) => g.id === pick)

  const save = async () => {
    if (!account) return
    const p = proxy.trim()
    if (pick !== 'direct' && !fromPool && p && !/^(https?|socks5h?):\/\/[^\s]+$/i.test(p)) return toast('代理格式：http://、https://、socks5:// 或 socks5h:// 开头', { isErr: true })
    if (pick === 'proxy' && !fromPool && !p) return toast('请填写代理地址，或从代理池分配', { isErr: true })
    const want = pick === 'direct' ? '' : p
    setBusy(true)
    try {
      const res = await api.updateAccount(account.id, {
        use_agent_proxy: pick !== 'proxy' && pick !== 'direct',
        exit_via: ['auto', 'proxy', 'direct'].includes(pick) ? '' : pick,
        ...(fromPool && pick !== 'direct' ? { proxy_from_pool: true } : want !== (account.proxy ?? '') ? { proxy: want } : {}),
      })
      if (res.health) app.mergeHealth([res.health])
      toast('出口已保存')
      app.reloadAccounts()
      onClose()
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  return (
    <>
      <Dialog
        open={Boolean(account) && !poolOpen}
        width={560}
        title="设置出口"
        description={account ? `${account.tenancy_name || account.name} 的 API 请求从哪里发出` : undefined}
        onClose={onClose}
        footer={
          <>
            <button className="btn" onClick={onClose}>
              取消
            </button>
            <button className="btn btn-primary" onClick={save} disabled={busy}>
              <Save /> {busy ? '验证并保存中…' : '保存'}
            </button>
          </>
        }
      >
        <div className="space-y-4">
          <div role="radiogroup" aria-label="出口" className="space-y-2">
            <Choice
              checked={pick === 'auto'}
              onSelect={() => setPick('auto')}
              title="自动"
              sub={online ? `用这个账号下在线的机器，现在有 ${online} 台` : '这个账号的机器装好 Agent 后自动启用；在那之前走代理或直连'}
            />
            <div className="pt-1 text-[12px] font-semibold text-ink-2">指定一台机器</div>
            {!machines && <p className="text-[12px] text-ink-3">正在读取这个账号的机器…</p>}
            {failed && <p className="text-[12px] text-bad">机器列表读取失败：{failed}</p>}
            {machines && !failed && list.length + others.length === 0 && <p className="text-[12px] text-ink-3">这个账号还没有机器</p>}
            {list.map((i) => {
              const g = nodes.find((n) => isOn(n, i))
              const can = i.lifecycle_state === 'RUNNING' && Boolean(i.public_ip)
              return (
                <Choice
                  key={i.id}
                  checked={pick === i.id || (Boolean(g) && pick === g?.id)}
                  onSelect={() => setPick(g && !(g.instance_id || g.metrics?.instance_id) ? g.id : i.id)}
                  disabled={!g}
                  title={i.display_name}
                  sub={
                    <>
                      <span className="mono">{i.public_ip || '没有公网 IP'}</span>
                      {i.lifecycle_state !== 'RUNNING' && ` · ${STATE_LABEL[i.lifecycle_state] ?? i.lifecycle_state}`}
                    </>
                  }
                  right={
                    g ? (
                      <Badge tone={g.online ? 'good' : 'neutral'} dot>
                        {g.online ? '在线' : 'Agent 离线'}
                      </Badge>
                    ) : (
                      <button
                        type="button"
                        className="btn btn-sm"
                        disabled={!can}
                        title={can ? undefined : '机器要在运行中，并且有公网 IP'}
                        onClick={() => {
                          onClose()
                          remote.open('agent', i)
                        }}
                      >
                        <Cpu /> 安装 Agent
                      </button>
                    )
                  }
                />
              )
            })}
            {others.map((g) => (
              <Choice
                key={g.id}
                checked={pick === g.id}
                onSelect={() => setPick(g.id)}
                title={g.name}
                sub={<span className="mono">{g.metrics?.public_ip || '等待上报 IP'}</span>}
                right={
                  <Badge tone={g.online ? 'good' : 'neutral'} dot>
                    {g.online ? '在线' : 'Agent 离线'}
                  </Badge>
                }
              />
            ))}
            {machines && !failed && !known && <Choice checked onSelect={() => undefined} title="之前指定的机器" sub="已经不在这个账号的机器列表里，请重新选择" />}
            <div className="pt-1 text-[12px] font-semibold text-ink-2">不用机器</div>
            <Choice checked={pick === 'proxy'} onSelect={() => setPick('proxy')} title="代理" sub="只走下面填的代理" />
            <Choice checked={pick === 'direct'} onSelect={() => setPick('direct')} title="面板直连" sub="用面板服务器自己的 IP" />
          </div>

          {pick !== 'direct' && (
            <div className="border-t border-line pt-3">
              <div className="mb-1.5 flex items-center justify-between gap-2">
                <span className="text-[13px] font-medium">{pick === 'proxy' ? '代理地址' : '机器离线时用的代理（可选）'}</span>
                <span className="flex gap-1.5">
                  {poolSize > 0 && (
                    <button type="button" className="btn btn-sm" aria-pressed={fromPool} onClick={() => setFromPool((v) => !v)}>
                      {fromPool ? '自己填写' : '从代理池分配'}
                    </button>
                  )}
                  <button type="button" className="btn btn-sm" onClick={() => setPoolOpen(true)}>
                    <Globe /> 代理池{poolSize ? `（${poolSize}）` : ''}
                  </button>
                </span>
              </div>
              {fromPool ? (
                <p className="rounded-md bg-surface-2 px-3 py-2 text-[13px] text-ink-2">保存时从 {poolSize} 个代理里分配用得最少的一个，并先测试能否连上 Oracle。</p>
              ) : (
                <input className="input mono" value={proxy} onChange={(e) => setProxy(e.target.value)} placeholder="socks5h://user:pass@1.2.3.4:1080" aria-label="代理地址" />
              )}
              {pick !== 'proxy' && !proxy && !fromPool && <p className="mt-1.5 text-[12px] text-ink-3">不填的话，机器离线时由面板直连。</p>}
            </div>
          )}
        </div>
      </Dialog>
      <ProxyPoolDialog
        open={poolOpen}
        assignDefault={false}
        onClose={() => setPoolOpen(false)}
        onSaved={(p) => {
          setPool({ ...p, items: asArray(p.items) })
          if (asArray(p.items).length && !proxy) setFromPool(true)
        }}
      />
      {remote.dialogs}
    </>
  )
}
