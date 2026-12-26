import { useState } from 'react'
import { Copy, Cpu, KeyRound, Play, Plus, RefreshCw, Terminal, Trash2 } from 'lucide-react'
import { AgentExecResult, AgentView, api } from '../../api'
import { useApp } from '../../app/store'
import { fmtAgo } from '../../lib/format'
import { copyText, errMsg, useAsync, useInterval, useNow } from '../../lib/hooks'
import { Badge, BulkBar, EmptyState, ErrorBanner, Field, PageHeader } from '../../ui/bits'
import { ConfirmDialog, Dialog, Drawer } from '../../ui/overlay'
import { Select } from '../../ui/Select'
import { useSshKeys } from '../../ui/SshKeySelect'
import { useToast } from '../../ui/toast'

function fmtUptime(sec: number) {
  if (!sec) return '—'
  const d = Math.floor(sec / 86400)
  const h = Math.floor((sec % 86400) / 3600)
  const m = Math.floor((sec % 3600) / 60)
  if (d > 0) return `${d}天 ${h}时`
  if (h > 0) return `${h}时 ${m}分`
  return `${m}分`
}

function Bar({ pct, label }: { pct: number; label: string }) {
  const p = Math.max(0, Math.min(100, pct))
  const tone = p >= 90 ? 'bg-bad' : p >= 75 ? 'bg-warn' : 'bg-accent'
  return (
    <div className="min-w-[100px]">
      <div className="mb-1 flex justify-between text-[11px] text-ink-2">
        <span>{label}</span>
        <span className="tabular-nums">{p.toFixed(0)}%</span>
      </div>
      <div className="h-1.5 overflow-hidden rounded-full bg-surface-3">
        <div className={`h-full rounded-full ${tone}`} style={{ width: `${p}%` }} />
      </div>
    </div>
  )
}

function buildInjectKeyCmd(pubKey: string): string {
  const safe = pubKey.trim().replace(/'/g, "'\\''")
  return `PUB='${safe}'; for u in root ubuntu opc; do d=$(eval echo ~$u 2>/dev/null); [ -d "$d" ] || continue; mkdir -p "$d/.ssh" && chmod 700 "$d/.ssh" && grep -qxF "$PUB" "$d/.ssh/authorized_keys" 2>/dev/null || echo "$PUB" >> "$d/.ssh/authorized_keys"; chmod 600 "$d/.ssh/authorized_keys"; chown -R "$u:$u" "$d/.ssh" 2>/dev/null || true; echo "OK: $u ($d/.ssh/authorized_keys)"; done`
}

export function AgentsPage() {
  const app = useApp()
  const toast = useToast()
  const now = useNow(5000)
  const { data, loading, error, reload } = useAsync(() => api.listAgents(), [])
  useInterval(() => reload(true), 5000)
  const agents = data ?? []

  const [selected, setSelected] = useState<string[]>([])
  const [createOpen, setCreateOpen] = useState(false)
  const [name, setName] = useState('')
  const [accountId, setAccountId] = useState('')
  const [enableProxy, setEnableProxy] = useState(true)
  const [created, setCreated] = useState<{ name: string; run_cmd: string; install_cmd: string; cloud_init: string } | null>(null)
  const [busy, setBusy] = useState(false)
  const [del, setDel] = useState<AgentView | null>(null)

  // Exec drawer supports 1 or multiple online agents
  const [execTargets, setExecTargets] = useState<AgentView[]>([])
  const [cmd, setCmd] = useState('uptime && free -h && df -h /')
  const [execBusy, setExecBusy] = useState(false)
  const [execResults, setExecResults] = useState<{ agent: AgentView; res?: AgentExecResult; err?: string }[]>([])
  const sshKeys = useSshKeys(execTargets.length > 0)
  const [injectKeyId, setInjectKeyId] = useState('')

  const doCreate = async () => {
    if (!name.trim()) return toast('请输入节点名称', { isErr: true })
    setBusy(true)
    try {
      const res = await api.createAgent({
        name: name.trim(),
        account_id: accountId || undefined,
        server_url: window.location.origin,
      })
      if (accountId && enableProxy) {
        await api.updateAccount(accountId, { use_agent_proxy: true }).catch(() => {})
        app.reloadAccounts()
      }
      setCreated(res)
      setCreateOpen(false)
      setName('')
      setAccountId('')
      reload(true)
      toast(accountId && enableProxy ? '已创建节点并自动开启该账号的 Agent 出口转发' : '已创建 Agent 节点，请在目标机器上运行安装命令')
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  const doDelete = async () => {
    if (!del) return
    setBusy(true)
    try {
      await api.deleteAgent(del.id)
      toast(`已移除节点「${del.name}」`)
      setDel(null)
      setSelected((s) => s.filter((x) => x !== del.id))
      reload(true)
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  const runExecOn = async (targets: AgentView[], command: string) => {
    if (!targets.length || !command.trim()) return
    setExecBusy(true)
    setExecResults([])
    const settled = await Promise.all(
      targets.map(async (agent) => {
        try {
          const res = await api.execAgent(agent.id, command.trim(), 60)
          return { agent, res }
        } catch (e) {
          return { agent, err: errMsg(e) }
        }
      }),
    )
    setExecResults(settled)
    setExecBusy(false)
  }

  const doInjectSshKey = () => {
    const list = sshKeys.data ?? []
    const key = list.find((k) => k.id === injectKeyId) ?? list.find((k) => k.is_default) ?? list[0]
    if (!key) return toast('请先在「计算 → SSH 密钥」生成或导入一个密钥', { isErr: true })
    const script = buildInjectKeyCmd(key.public_key)
    setCmd(script)
    runExecOn(execTargets, script)
  }

  const onlineAgents = agents.filter((a) => a.online)
  const selectedOnline = agents.filter((a) => selected.includes(a.id) && a.online)

  return (
    <>
      <PageHeader
        icon={Terminal}
        title="节点控制（Agent）"
        description={`通过反向长连接纳管你的云服务器：实时监控负载、免 SSH 远程批量执行命令、一键修复 SSH 公钥，并可作为绑定账号的原生区 OCI API 出口代理（在线 ${onlineAgents.length} / ${agents.length}）。`}
        actions={
          <>
            <button className="btn" onClick={() => reload()} disabled={loading}>
              <RefreshCw className={loading ? 'animate-spin' : ''} /> 刷新
            </button>
            <button className="btn btn-primary" onClick={() => setCreateOpen(true)}>
              <Plus /> 添加节点
            </button>
          </>
        }
      />

      {error && <ErrorBanner error={error} onRetry={() => reload()} />}

      {selected.length > 0 && (
        <div className="mb-3">
          <BulkBar count={selected.length} onClear={() => setSelected([])}>
            <button
              className="btn btn-sm btn-primary"
              disabled={selectedOnline.length === 0}
              onClick={() => {
                setExecTargets(selectedOnline)
                setExecResults([])
              }}
            >
              <Terminal /> 批量执行命令（{selectedOnline.length} 在线）
            </button>
          </BulkBar>
        </div>
      )}

      {!loading && agents.length === 0 ? (
        <EmptyState
          icon={Terminal}
          title="还没有接入任何节点"
          action={
            <button className="btn btn-primary" onClick={() => setCreateOpen(true)}>
              <Plus /> 添加第一个节点
            </button>
          }
        >
          在被控机上运行一条 <code className="mono">oci-pilot agent</code> 命令即可反向接入面板，无需开放任何入站端口，换 IP 后自动重连。
        </EmptyState>
      ) : (
        <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
          {agents.map((a) => {
            const m = a.metrics
            const memPct = m && m.mem_total_mb > 0 ? (m.mem_used_mb / m.mem_total_mb) * 100 : 0
            const diskPct = m && m.disk_total_gb > 0 ? (m.disk_used_gb / m.disk_total_gb) * 100 : 0
            const checked = selected.includes(a.id)
            return (
              <div key={a.id} className={`card p-4 transition-colors ${checked ? 'border-accent' : ''}`}>
                <div className="flex items-start justify-between gap-3">
                  <div className="flex min-w-0 items-start gap-2.5">
                    <input
                      type="checkbox"
                      className="mt-1"
                      checked={checked}
                      onChange={() => setSelected((s) => (checked ? s.filter((x) => x !== a.id) : [...s, a.id]))}
                    />
                    <div className="min-w-0">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-semibold text-ink">{a.name}</span>
                        <Badge tone={a.online ? 'good' : 'neutral'} dot pulse={a.online}>
                          {a.online ? '在线' : '离线'}
                        </Badge>
                        {a.account_name && <Badge tone="info">出口账号: {a.account_name}</Badge>}
                      </div>
                      <div className="mt-1 flex flex-wrap gap-x-3 gap-y-0.5 text-[12px] text-ink-3">
                        <span className="mono">{m?.public_ip || '等待上报 IP'}</span>
                        {m?.hostname && <span>{m.hostname}</span>}
                        {m?.arch && <span>{m.os}/{m.arch}</span>}
                        {a.last_seen_at && <span>心跳 {fmtAgo(a.last_seen_at, now)}</span>}
                      </div>
                    </div>
                  </div>
                  <div className="flex flex-none items-center gap-1.5">
                    <button
                      className="btn btn-sm"
                      disabled={!a.online}
                      onClick={() => {
                        setExecTargets([a])
                        setExecResults([])
                      }}
                    >
                      <Terminal /> 远程命令
                    </button>
                    <button className="btn btn-sm btn-danger-ghost" onClick={() => setDel(a)}>
                      <Trash2 />
                    </button>
                  </div>
                </div>

                {m ? (
                  <div className="mt-4 grid grid-cols-3 gap-3 border-t border-line pt-3">
                    <Bar pct={m.cpu_pct} label={`CPU`} />
                    <Bar pct={memPct} label={`内存 ${m.mem_used_mb}/${m.mem_total_mb}M`} />
                    <Bar pct={diskPct} label={`磁盘 ${m.disk_used_gb}/${m.disk_total_gb}G`} />
                  </div>
                ) : (
                  <div className="mt-3 border-t border-line pt-2.5 text-[12px] text-ink-3">
                    等待节点首次心跳上报…（在目标机器运行安装命令后数秒内上线）
                  </div>
                )}

                {m && (
                  <div className="mt-2.5 flex flex-wrap items-center justify-between text-[11px] text-ink-3">
                    <span>运行时间：{fmtUptime(m.uptime_sec)}</span>
                    <span className="mono">
                      RX {(m.net_rx_bytes / 1e9).toFixed(2)} GB · TX {(m.net_tx_bytes / 1e9).toFixed(2)} GB · v{m.version}
                    </span>
                  </div>
                )}
              </div>
            )
          })}
        </div>
      )}

      <Dialog
        open={createOpen}
        title="添加受控节点（Agent）"
        description="生成节点专属 Token 与安装命令。绑定云账号后，可在「租户账号 → 编辑」中开启「优先通过在线 Agent 转发 API」。"
        onClose={() => setCreateOpen(false)}
        footer={
          <>
            <button className="btn" onClick={() => setCreateOpen(false)}>
              取消
            </button>
            <button className="btn btn-primary" onClick={doCreate} disabled={busy}>
              <Cpu /> {busy ? '生成中…' : '生成接入命令'}
            </button>
          </>
        }
      >
        <div className="space-y-3">
          <Field label="节点名称" hint="便于识别，如 frankfurt-arm-1">
            <input className="input" autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="osaka-amd-01" />
          </Field>
          <Field label="绑定云账号（可选）" hint="绑定后，该账号开启「通过 Agent 转发 API」时会自动借用此节点的公网 IP 发起请求">
            <Select className="select" value={accountId} onChange={(e) => setAccountId(e.target.value)}>
              <option value="">不绑定（仅做监控与远程命令）</option>
              {app.accounts.map((a) => (
                <option key={a.id} value={a.id}>
                  {a.tenancy_name || a.name} ({a.region})
                </option>
              ))}
            </Select>
            {accountId && (
              <label className="mt-2 flex cursor-pointer items-center gap-2 text-[13px]">
                <input type="checkbox" checked={enableProxy} onChange={(e) => setEnableProxy(e.target.checked)} />
                同时自动开启该账号的「优先通过在线 Agent 转发 API」
              </label>
            )}
          </Field>
        </div>
      </Dialog>

      <Dialog
        open={Boolean(created)}
        title={`节点「${created?.name}」接入命令`}
        description="Token 仅显示这一次，请复制到目标服务器运行。"
        onClose={() => setCreated(null)}
        footer={
          <button className="btn btn-primary" onClick={() => setCreated(null)}>
            完成
          </button>
        }
      >
        {created && (
          <div className="space-y-4">
            <div>
              <div className="mb-1 flex items-center justify-between text-[12px] font-medium text-ink-2">
                <span>一键安装并常驻（systemd）</span>
                <button className="btn btn-sm" onClick={() => copyText(created.install_cmd).then(() => toast('已复制安装命令'))}>
                  <Copy /> 复制
                </button>
              </div>
              <pre className="max-h-40 overflow-auto rounded-lg border border-line bg-surface-2 p-2.5 text-[11px] mono whitespace-pre-wrap break-all">
                {created.install_cmd}
              </pre>
            </div>
            <div>
              <div className="mb-1 flex items-center justify-between text-[12px] font-medium text-ink-2">
                <span>已有 oci-pilot 二进制时直接运行</span>
                <button className="btn btn-sm" onClick={() => copyText(created.run_cmd).then(() => toast('已复制运行命令'))}>
                  <Copy /> 复制
                </button>
              </div>
              <pre className="overflow-auto rounded-lg border border-line bg-surface-2 p-2.5 text-[11px] mono whitespace-pre-wrap break-all">
                {created.run_cmd}
              </pre>
            </div>
          </div>
        )}
      </Dialog>

      <Drawer
        open={execTargets.length > 0}
        onClose={() => setExecTargets([])}
        width={680}
        title={execTargets.length === 1 ? `远程命令 · ${execTargets[0].name}` : `批量远程命令 · ${execTargets.length} 个在线节点`}
        description={execTargets.map((a) => `${a.name}${a.metrics?.public_ip ? ` (${a.metrics.public_ip})` : ''}`).join('、')}
      >
        <div className="space-y-4">
          <div className="rounded-lg border border-line bg-surface-2 p-3">
            <div className="mb-2 flex items-center gap-1.5 text-[12px] font-semibold text-ink-2">
              <KeyRound className="h-3.5 w-3.5" /> 一键写入 SSH 公钥（修复连不上机器）
            </div>
            <div className="flex flex-wrap items-center gap-2">
              <Select className="select input-sm flex-1" value={injectKeyId} onChange={(e) => setInjectKeyId(e.target.value)}>
                <option value="">使用项目默认 SSH 密钥</option>
                {(sshKeys.data ?? []).map((k) => (
                  <option key={k.id} value={k.id}>
                    {k.name} ({k.fingerprint.slice(0, 16)}…)
                  </option>
                ))}
              </Select>
              <button type="button" className="btn btn-sm" disabled={execBusy || !(sshKeys.data?.length)} onClick={doInjectSshKey}>
                <KeyRound /> 写入 authorized_keys
              </button>
            </div>
          </div>

          <div className="flex flex-wrap gap-1.5">
            {[
              ['系统状态', 'uptime && free -h && df -h /'],
              ['查看公网 IP', 'curl -fsS4 https://api.ipify.org; echo'],
              ['Docker 容器', 'docker ps --format "table {{.Names}}\\t{{.Status}}\\t{{.Ports}}"'],
              ['网络端口', 'ss -tulpn | head -n 30'],
            ].map(([label, c]) => (
              <button key={label} type="button" className="btn btn-sm" onClick={() => setCmd(c)}>
                {label}
              </button>
            ))}
          </div>
          <Field label="Shell 命令（sh -c）">
            <textarea rows={3} className="textarea mono" value={cmd} onChange={(e) => setCmd(e.target.value)} />
          </Field>
          <button className="btn btn-primary" disabled={execBusy || !cmd.trim()} onClick={() => runExecOn(execTargets, cmd)}>
            <Play /> {execBusy ? '执行中…' : execTargets.length > 1 ? `在 ${execTargets.length} 个节点并发执行` : '执行命令'}
          </button>

          {execResults.length > 0 && (
            <div className="space-y-3">
              {execResults.map(({ agent, res, err }) => (
                <div key={agent.id} className="space-y-2 rounded-lg border border-line bg-surface-2 p-3">
                  <div className="flex items-center justify-between text-[12px]">
                    <span className="font-semibold text-ink">
                      {agent.name}
                      {agent.metrics?.public_ip && <span className="ml-2 mono font-normal text-ink-3">{agent.metrics.public_ip}</span>}
                    </span>
                    <div className="flex items-center gap-2">
                      {res ? (
                        <>
                          <Badge tone={res.exit_code === 0 && !res.error ? 'good' : 'bad'}>退出码 {res.exit_code}</Badge>
                          <span className="mono text-ink-3">{res.duration_ms} ms</span>
                        </>
                      ) : (
                        <Badge tone="bad">失败</Badge>
                      )}
                    </div>
                  </div>
                  {(err || res?.error) && <p className="text-[12px] text-bad">{err || res?.error}</p>}
                  {res?.stdout && (
                    <pre className="max-h-64 overflow-auto rounded bg-surface p-2.5 text-[12px] mono whitespace-pre-wrap break-all">
                      {res.stdout}
                    </pre>
                  )}
                  {res?.stderr && (
                    <pre className="max-h-40 overflow-auto rounded bg-bad-soft/40 p-2.5 text-[12px] mono text-bad whitespace-pre-wrap break-all">
                      {res.stderr}
                    </pre>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
      </Drawer>

      <ConfirmDialog
        open={Boolean(del)}
        tone="danger"
        title="移除节点"
        description={del?.name}
        confirmLabel="移除"
        busy={busy}
        onClose={() => setDel(null)}
        onConfirm={doDelete}
      >
        <p className="text-ink-2">移除后该节点的 Token 立即失效，无法再上报心跳或转发代理。</p>
      </ConfirmDialog>
    </>
  )
}
