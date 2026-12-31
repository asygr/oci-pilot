import { useEffect, useMemo, useState } from 'react'
import { CheckCircle2, ChevronDown, Copy, Cpu, Crosshair, HardDriveDownload, KeyRound, LifeBuoy, ListChecks, Plus, RefreshCw, RotateCcw, Square, Trash2, Undo2 } from 'lucide-react'
import { api2 } from '../../api2'
import { api, FleetInstance, TaskView } from '../../api'
import { useApp } from '../../app/store'
import { fmtAgo, fmtTime } from '../../lib/format'
import { copyText, errMsg, useAsync, useInterval, useNow } from '../../lib/hooks'
import { href, Route, setQuery } from '../../lib/router'
import { Badge, EmptyState, ErrorBanner, Field, KV, PageHeader, SearchInput } from '../../ui/bits'
import { Column, DataTable } from '../../ui/DataTable'
import { ConfirmDialog, Dialog, Drawer } from '../../ui/overlay'
import { useToast } from '../../ui/toast'
import { instPath } from '../instances/actions'
import { useExtraActions } from '../instances/actions2'
import { ReimageDialog } from '../instances/ReimageDialog'
import { useRemoteActions } from '../instances/RemoteActions'
import { Menu, MenuItem } from '../../ui/Menu'
import { useAccountInstances } from './ReservedIpsPage'
import { Select } from '../../ui/Select'

const STATUS: Record<TaskView['status'], { label: string; tone: 'info' | 'good' | 'bad' | 'neutral' }> = {
  RUNNING: { label: '运行中', tone: 'info' },
  SUCCEEDED: { label: '已完成', tone: 'good' },
  FAILED: { label: '失败', tone: 'bad' },
  STOPPED: { label: '已停止', tone: 'neutral' },
}
const statusOf = (t: TaskView) =>
  t.kind === 'IP_HUNT' && t.status === 'SUCCEEDED' ? { label: '已命中', tone: 'good' as const } : t.kind === 'IP_HUNT' && t.status === 'FAILED' ? { label: '未命中', tone: 'bad' as const } : STATUS[t.status]
const KIND: Record<TaskView['kind'], string> = { IP_HUNT: '刷 IP', RESCUE: '进入救援', RESCUE_EXIT: '结束救援', RESCUE_KEY: '写入新密钥', AGENT_INSTALL: '安装 Agent', REINSTALL: 'DD 重装', REIMAGE: '换系统盘', ONBOARD: '接入新机器' }

/** A task that left the boot volume off its instance (no later successful exit). A failed or stopped one counts too. */
export function openRescue(tasks: TaskView[], t: TaskView) {
  if ((t.kind !== 'RESCUE' && t.kind !== 'RESCUE_KEY') || t.status === 'RUNNING' || !t.result?.boot_volume_id || t.result.restored) return false
  return !tasks.some((x) => x.kind === 'RESCUE_EXIT' && x.params.instance_id === t.params.instance_id && x.started_at > t.started_at && (x.status === 'SUCCEEDED' || x.status === 'RUNNING'))
}

export function IpHuntPage({ route }: { route: Route }) {
  const app = useApp()
  const toast = useToast()
  const now = useNow(1000)
  const q = route.query.get('q') ?? ''
  const kind = route.query.get('kind') ?? (route.path.startsWith('/network/ip-hunt') ? 'IP_HUNT' : '')
  const [view, setView] = useState<string | null>(route.query.get('view'))
  const [create, setCreate] = useState(false)
  const [pick, setPick] = useState<PickKind | null>(null)
  const remote = useRemoteActions()
  const extra = useExtraActions(() => reload(true))
  // A task started from a dialog on this page navigates to ?view=<id>: follow it.
  const viewParam = route.query.get('view')
  useEffect(() => {
    if (viewParam) setView(viewParam)
  }, [viewParam])
  const newItems: MenuItem[] = [
    { label: '定向刷 IP', icon: Crosshair, hint: '反复换临时公网 IP，直到落入指定网段', onSelect: () => setCreate(true) },
    { label: '安装 Agent', icon: Cpu, hint: '给已有实例装上监控 Agent', onSelect: () => setPick('agent') },
    { label: '找回登录（私钥丢了）', icon: KeyRound, hint: '写入一把新密钥，数据保留，需停机几分钟', onSelect: () => setPick('key') },
    { label: '重装系统', icon: RotateCcw, hint: '同一种系统换版本或恢复干净状态，公网 IP 不变', onSelect: () => setPick('image') },
    { label: 'DD 重装系统', icon: HardDriveDownload, hint: '用 DD 脚本重装成其他系统', onSelect: () => setPick('dd') },
    { label: '救援模式', icon: LifeBuoy, hint: '把引导卷挂到另一台机器修复', onSelect: () => setPick('rescue') },
  ]
  const newButton = (primary: boolean) => (
    <Menu
      items={newItems}
      width={260}
      trigger={(p) => (
        <button className={primary ? 'btn btn-primary' : 'btn'} {...p}>
          <Plus /> 新建任务 <ChevronDown />
        </button>
      )}
    />
  )
  const [del, setDel] = useState<TaskView | null>(null)
  const [image, setImage] = useState<FleetInstance | null>(null)

  const { data, loading, error, reload } = useAsync(() => api.listTasks(), [])
  useInterval(() => reload(true), 4000)

  const rows = useMemo(() => {
    const term = q.trim().toLowerCase()
    return (data ?? [])
      .filter((t) => !kind || t.kind.startsWith(kind))
      .filter((t) => app.scopedIds.includes(t.account_id))
      .filter((t) => !term || `${t.title} ${t.account_name} ${(t.params.cidrs ?? []).join(' ')} ${t.result?.ip ?? ''}`.toLowerCase().includes(term))
  }, [data, q, app.scopedIds, kind])

  const exitRescue = (t: TaskView) =>
    api2
      .startRescue({
        account_id: t.account_id,
        region: t.region,
        mode: 'exit',
        instance_id: t.params.instance_id,
        instance_name: t.params.instance_name,
        helper_id: t.result?.helper_id ?? t.params.helper_id ?? '',
        helper_name: t.result?.helper_name ?? t.params.helper_name ?? '',
        boot_volume_id: t.result?.boot_volume_id,
        attachment_id: t.result?.attachment_id,
      })
      .then(() => (toast('已开始结束救援：卸载磁盘 → 装回引导卷 → 开机'), reload(true)))
      .catch((e) => toast(errMsg(e), { isErr: true }))
  /** Same steps again, e.g. after opening port 22. */
  const again = (t: TaskView) => {
    const server = t.params.server ?? t.params.server_url
    return api2
      .onboard(t.account_id, t.params.instance_id, t.region, { install_agent: Boolean(server), server_url: server ?? undefined })
      .then((n) => (toast('已重新开始接入'), setView(n.id), reload(true)))
      .catch((e) => toast(errMsg(e), { isErr: true }))
  }
  const canRetry = (t: TaskView) => (t.kind === 'ONBOARD' || (t.kind === 'REIMAGE' && Boolean(t.result?.new_volume_id))) && (t.status === 'FAILED' || t.status === 'STOPPED')
  /** Same instance and ranges, for as many tries again. */
  const huntAgain = (t: TaskView) =>
    api
      .startIpHunt({
        account_id: t.account_id,
        region: t.region,
        instance_id: t.params.instance_id,
        instance_name: t.params.instance_name,
        cidrs: t.params.cidrs ?? [],
        max_attempts: t.params.max_attempts ?? 30,
        interval_sec: t.params.interval_sec ?? 30,
      })
      .then((n) => (toast('已接着刷，目标网段不变'), setView(n.id), reload(true)))
      .catch((e) => toast(errMsg(e), { isErr: true }))
  const canHunt = (t: TaskView) => t.kind === 'IP_HUNT' && (t.status === 'FAILED' || t.status === 'STOPPED')
  const current = rows.find((t) => t.id === view) ?? null

  const stop = (t: TaskView) =>
    api
      .stopTask(t.id)
      .then(() => (toast('任务已停止'), reload(true)))
      .catch((e) => toast(errMsg(e), { isErr: true }))

  const columns: Column<TaskView>[] = [
    {
      id: 'title',
      header: '实例',
      lock: true,
      sortValue: (t) => t.params.instance_name,
      cell: (t) => (
        <div>
          <button className="link text-left" onClick={() => setView(t.id)}>
            {t.params.instance_name || t.params.instance_id.slice(-10)}
          </button>
          <span className="block text-[12px] text-ink-3">
            {t.account_name} · {t.region}
          </span>
        </div>
      ),
    },
    { id: 'kind', header: '类型', sortValue: (t) => t.kind, cell: (t) => <Badge tone={t.kind === 'IP_HUNT' ? 'info' : t.kind === 'AGENT_INSTALL' || t.kind === 'ONBOARD' ? 'neutral' : 'warn'}>{KIND[t.kind] ?? t.kind}</Badge> },
    {
      id: 'status',
      header: '状态',
      sortValue: (t) => t.status,
      cell: (t) => (
        <span className="flex items-center gap-1">
          <Badge tone={statusOf(t).tone} dot pulse={t.status === 'RUNNING'}>
            {statusOf(t).label}
          </Badge>
          {openRescue(data ?? [], t) && <Badge tone="warn">救援中</Badge>}
        </span>
      ),
    },
    {
      id: 'cidrs',
      header: '目标',
      cell: (t) =>
        t.kind === 'IP_HUNT' ? (
          <span className="mono text-[12px]">{(t.params.cidrs ?? []).join(', ')}</span>
        ) : t.kind.startsWith('RESCUE') ? (
          <span className="text-[12px] text-ink-2">救援机 {t.params.helper_name}</span>
        ) : (
          <span className="text-[12px] text-ink-2">
            {t.kind === 'REINSTALL' ? `${t.params.os} · ` : t.kind === 'REIMAGE' ? t.params.source_name : ''}
            <span className="mono">{t.params.ip ?? (t.kind === 'ONBOARD' ? t.result?.ip : '')}</span>
          </span>
        ),
    },
    { id: 'attempts', header: '进度', align: 'right', sortValue: (t) => t.attempts, cell: (t) => (t.kind === 'IP_HUNT' ? `${t.attempts} / ${t.params.max_attempts}` : '—') },
    {
      id: 'ip',
      header: '最新 IP',
      cell: (t) =>
        t.result?.ip ? (
          <span className="inline-flex items-center gap-1">
            <span className={`mono ${t.result.hit ? 'font-semibold text-ink' : 'text-ink-2'}`}>{t.result.ip}</span>
            {t.result.hit && (
              <span className="inline-flex items-center gap-0.5 text-[11px] text-ink-2">
                <CheckCircle2 className="h-3.5 w-3.5 text-good" />
                命中
              </span>
            )}
          </span>
        ) : (
          <span className="text-ink-3">—</span>
        ),
    },
    {
      id: 'next',
      header: '下次尝试',
      cell: (t) => {
        if (t.status !== 'RUNNING' || !t.next_run_at) return <span className="text-ink-3">—</span>
        const s = Math.max(0, Math.round((new Date(t.next_run_at).getTime() - now) / 1000))
        return <span className="mono">{s}s</span>
      },
    },
    { id: 'started', header: '开始于', sortValue: (t) => t.started_at, cell: (t) => <span className="text-ink-2">{fmtAgo(t.started_at, now)}</span> },
  ]

  return (
    <>
      <PageHeader
        icon={ListChecks}
        title="后台任务"
        description="接入新机器、重装、刷 IP、安装 Agent、救援模式等长时间运行的操作，在这里看进度和日志。面板重启后会自动接着做，结束时推送通知。"
        actions={
          <>
            <button className="btn" onClick={() => reload()} disabled={loading}>
              <RefreshCw className={loading ? 'animate-spin' : ''} /> 刷新
            </button>
            {newButton(kind !== 'IP_HUNT')}
            {kind === 'IP_HUNT' && (
              <button className="btn btn-primary" onClick={() => setCreate(true)}>
                <Crosshair /> 新建刷 IP
              </button>
            )}
          </>
        }
      />
      {error && <ErrorBanner error={error} onRetry={() => reload()} />}
      {!loading && (data?.length ?? 0) === 0 ? (
        <EmptyState
          icon={ListChecks}
          title="还没有后台任务"
          action={newButton(true)}
        >
          从实例的「更多操作」菜单发起的刷 IP、DD 重装、安装 Agent、救援，也都会出现在这里。
        </EmptyState>
      ) : (
        <DataTable
          storageKey="ip-hunt"
          rows={rows}
          columns={columns}
          rowKey={(t) => t.id}
          loading={loading && !data}
          onRowClick={(t) => setView(t.id)}
          activeKey={view ?? undefined}
          defaultSort={{ id: 'started', dir: -1 }}
          rowMenu={(t) => [
            ...(openRescue(data ?? [], t) ? [{ label: '结束救援（装回引导卷并开机）', icon: Undo2, onSelect: () => exitRescue(t) }] : []),
            ...(canRetry(t) ? [{ label: '重新接入', icon: RefreshCw, onSelect: () => again(t) }] : []),
            ...(canHunt(t) ? [{ label: '接着刷', icon: Crosshair, onSelect: () => huntAgain(t) }] : []),
            { label: '复制最新 IP', icon: Copy, disabled: !t.result?.ip, onSelect: () => copyText(t.result?.ip ?? '').then(() => toast('已复制')) },
            { label: '停止', icon: Square, disabled: t.status !== 'RUNNING', onSelect: () => stop(t) },
            'sep',
            { label: '删除', icon: Trash2, danger: true, onSelect: () => setDel(t) },
          ]}
          toolbar={
            <>
              <SearchInput value={q} onChange={(v) => setQuery({ q: v })} placeholder="实例、账号、网段、IP…" width={220} />
              <div className="seg">
                {[
                  ['', '全部'],
                  ['IP_HUNT', '刷 IP'],
                  ['RESCUE', '救援'],
                  ['ONBOARD', '接入'],
                  ['REI', '重装'],
                  ['AGENT_INSTALL', 'Agent'],
                ].map(([k, l]) => (
                  <button key={k} type="button" aria-pressed={kind === k} onClick={() => setQuery({ kind: k || null })}>
                    {l}
                  </button>
                ))}
              </div>
            </>
          }
        />
      )}

      <Drawer
        open={Boolean(current)}
        onClose={() => setView(null)}
        width={620}
        title={current?.title ?? ''}
        description={current ? `${current.account_name} · ${current.region}` : undefined}
        footer={
          current?.status === 'RUNNING' ? (
            <button className="btn" onClick={() => current && stop(current)}>
              <Square /> 停止任务
            </button>
          ) : current && openRescue(data ?? [], current) ? (
            <button className="btn btn-primary" onClick={() => exitRescue(current)}>
              <LifeBuoy /> 结束救援
            </button>
          ) : current && canRetry(current) ? (
            <button className="btn btn-primary" onClick={() => again(current)}>
              <RefreshCw /> 重新接入
            </button>
          ) : current && canHunt(current) ? (
            <button className="btn btn-primary" onClick={() => huntAgain(current)}>
              <Crosshair /> 接着刷
            </button>
          ) : undefined
        }
      >
        {current && (
          <>
            <KV
              items={[
                { k: '状态', v: <Badge tone={statusOf(current).tone}>{statusOf(current).label}</Badge> },
                { k: '实例', v: <a className="link" href={href(instPath({ account_id: current.account_id, id: current.params.instance_id }))}>{current.params.instance_name}</a> },
                ...(current.kind === 'IP_HUNT'
                  ? [
                      { k: '目标网段', v: <span className="mono">{(current.params.cidrs ?? []).join(', ')}</span> },
                      { k: '进度', v: `${current.attempts} / ${current.params.max_attempts}，间隔 ${current.params.interval_sec}s` },
                      { k: '最新 IP', v: current.result?.ip ? <span className="mono">{current.result.ip}{current.result.hit ? `（命中 ${current.result.hit}）` : ''}</span> : '—' },
                    ]
                  : current.kind === 'REINSTALL'
                    ? [
                        { k: '新系统', v: current.params.os },
                        { k: '登录', v: <span className="mono">ssh -p {current.params.ssh_port} root@{current.params.ip}</span> },
                        { k: '密钥', v: `${current.params.key_name}${current.params.key_generated ? '（新生成，可在 安全与备份 › SSH 密钥 导出私钥）' : ''}` },
                      ]
                    : current.kind === 'AGENT_INSTALL'
                      ? [{ k: '公网 IP', v: <span className="mono">{current.params.ip}</span> }]
                      : current.kind === 'ONBOARD' || current.kind === 'REIMAGE'
                        ? [
                            ...(current.kind === 'REIMAGE' ? [{ k: '新系统盘', v: current.params.source_name || '—' }] : []),
                            { k: '登录', v: current.result?.user && current.result.ip ? <span className="mono">ssh {current.result.user}@{current.result.ip}</span> : '—' },
                          ]
                      : [{ k: current.kind === 'RESCUE_KEY' ? '辅助机' : '救援机', v: current.params.helper_name || '—' }]),
                { k: '开始时间', v: fmtTime(current.started_at) },
                ...(current.last_error ? [{ k: '最近错误', v: <span className="text-bad">{current.last_error}</span> }] : []),
              ]}
            />
            <div className="mt-4 mb-1.5 text-[12px] font-semibold text-ink-2">运行日志</div>
            <pre className="mono max-h-[420px] overflow-auto rounded-lg bg-[#0d1117] p-3 text-[11.5px] leading-relaxed text-[#c9d1d9]">
              {current.logs.slice().reverse().join('\n') || '暂无日志'}
            </pre>
          </>
        )}
      </Drawer>

      <NewHuntDialog open={create} onClose={() => setCreate(false)} onDone={() => reload(true)} />

      <PickInstanceDialog
        kind={pick}
        onClose={() => setPick(null)}
        onPick={(inst) => {
          const k = pick
          setPick(null)
          if (k === 'rescue') extra.openRescue(inst)
          else if (k === 'image') setImage(inst)
          else if (k) remote.open(k, inst)
        }}
      />
      <ReimageDialog inst={image} onClose={() => setImage(null)} />
      {remote.dialogs}
      {extra.dialogs}
      <ConfirmDialog
        open={Boolean(del)}
        tone="danger"
        title="删除任务"
        description={del?.title}
        confirmLabel="删除"
        onClose={() => setDel(null)}
        onConfirm={() => {
          if (!del) return
          api
            .deleteTask(del.id)
            .then(() => (toast('已删除'), reload(true)))
            .catch((e) => toast(errMsg(e), { isErr: true }))
            .finally(() => setDel(null))
        }}
      >
        <p className="text-ink-2">运行中的任务会先停止。</p>
      </ConfirmDialog>
    </>
  )
}

function NewHuntDialog({ open, onClose, onDone }: { open: boolean; onClose: () => void; onDone: () => void }) {
  const app = useApp()
  const toast = useToast()
  const [acc, setAcc] = useState('')
  const [region, setRegion] = useState('')
  const [inst, setInst] = useState('')
  const [cidrs, setCidrs] = useState('')
  const [max, setMax] = useState(30)
  const [interval, setIntervalSec] = useState(30)
  const [busy, setBusy] = useState(false)
  const accountId = acc || ((app.scope !== 'ALL' && app.scopedIds[0]) || app.accounts[0]?.id || '')
  const account = app.accounts.find((a) => a.id === accountId)
  const regionOpts = account?.subscribed_regions?.length ? account.subscribed_regions : account ? [account.region] : []
  const reg = regionOpts.includes(region) ? region : regionOpts[0] ?? ''
  const instances = useAccountInstances(open ? accountId : '', reg)
  const chosen = instances?.find((i) => i.id === inst)

  const submit = async () => {
    const list = cidrs.split(/[\s,，]+/).map((c) => c.trim()).filter(Boolean)
    if (!chosen) return toast('请选择实例', { isErr: true })
    if (!list.length) return toast('请填写目标网段', { isErr: true })
    setBusy(true)
    try {
      await api.startIpHunt({ account_id: accountId, region: reg, instance_id: chosen.id, instance_name: chosen.display_name, cidrs: list, max_attempts: max, interval_sec: interval })
      toast('任务已启动')
      onDone()
      onClose()
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog
      open={open}
      title="新建刷 IP 任务"
      width={540}
      onClose={onClose}
      footer={
        <>
          <button className="btn" onClick={onClose}>
            取消
          </button>
          <button className="btn btn-primary" onClick={submit} disabled={busy}>
            <Crosshair /> {busy ? '启动中…' : '开始'}
          </button>
        </>
      }
    >
      <div className="grid gap-3 sm:grid-cols-2">
        <Field label="账号">
          <Select className="select" value={accountId} onChange={(e) => (setAcc(e.target.value), setInst(''))}>
            {app.accounts.map((a) => (
              <option key={a.id} value={a.id}>
                {a.tenancy_name || a.name}
              </option>
            ))}
          </Select>
        </Field>
        <Field label="区域">
          <Select className="select" value={reg} onChange={(e) => (setRegion(e.target.value), setInst(''))}>
            {regionOpts.map((r) => (
              <option key={r}>{r}</option>
            ))}
          </Select>
        </Field>
        <Field label="实例" className="sm:col-span-2">
          <Select className="select" value={inst} onChange={(e) => setInst(e.target.value)} disabled={!instances}>
            <option value="">{instances ? '选择实例…' : '加载中…'}</option>
            {(instances ?? []).map((i) => (
              <option key={i.id} value={i.id}>
                {i.display_name} {i.public_ip ? `· ${i.public_ip}` : ''}
              </option>
            ))}
          </Select>
        </Field>
        <Field label="目标网段" hint="每行或逗号分隔，例如 129.146.0.0/16" className="sm:col-span-2">
          <textarea rows={3} className="textarea mono" value={cidrs} onChange={(e) => setCidrs(e.target.value)} />
        </Field>
        <Field label="最多尝试次数">
          <input type="number" className="input" min={1} max={500} value={max} onChange={(e) => setMax(Number(e.target.value))} />
        </Field>
        <Field label="间隔（秒）">
          <input type="number" className="input" min={10} value={interval} onChange={(e) => setIntervalSec(Number(e.target.value))} />
        </Field>
      </div>
    </Dialog>
  )
}

type PickKind = 'agent' | 'key' | 'dd' | 'image' | 'rescue'
const PICK_TITLE: Record<PickKind, string> = { agent: '安装 Agent', key: '找回登录', dd: 'DD 重装系统', image: '重装系统', rescue: '救援模式' }

/** Step one of a task started from this page: choose the instance, then the usual dialog opens. */
function PickInstanceDialog({ kind, onClose, onPick }: { kind: PickKind | null; onClose: () => void; onPick: (i: FleetInstance) => void }) {
  const app = useApp()
  const [acc, setAcc] = useState('')
  const [region, setRegion] = useState('')
  const [inst, setInst] = useState('')
  const accountId = acc || ((app.scope !== 'ALL' && app.scopedIds[0]) || app.accounts[0]?.id || '')
  const account = app.accounts.find((a) => a.id === accountId)
  const regionOpts = account?.subscribed_regions?.length ? account.subscribed_regions : account ? [account.region] : []
  const reg = regionOpts.includes(region) ? region : regionOpts[0] ?? ''
  const instances = useAccountInstances(kind ? accountId : '', reg)
  const usable = (instances ?? []).filter((i) => i.lifecycle_state !== 'TERMINATED' && i.lifecycle_state !== 'TERMINATING')
  const chosen = usable.find((i) => i.id === inst)
  const next = () => {
    if (!chosen || !account) return
    onPick({ ...chosen, account_id: account.id, account_name: account.name, tenancy_name: account.tenancy_name, user_email: account.user_email })
    setInst('')
  }

  return (
    <Dialog
      open={kind !== null}
      title={kind ? `${PICK_TITLE[kind]} · 选择实例` : ''}
      width={500}
      onClose={onClose}
      footer={
        <>
          <button className="btn" onClick={onClose}>
            取消
          </button>
          <button className="btn btn-primary" onClick={next} disabled={!chosen}>
            下一步
          </button>
        </>
      }
    >
      <div className="grid gap-3 sm:grid-cols-2">
        <Field label="账号">
          <Select className="select" value={accountId} onChange={(e) => (setAcc(e.target.value), setInst(''))}>
            {app.accounts.map((a) => (
              <option key={a.id} value={a.id}>
                {a.tenancy_name || a.name}
              </option>
            ))}
          </Select>
        </Field>
        <Field label="区域">
          <Select className="select" value={reg} onChange={(e) => (setRegion(e.target.value), setInst(''))}>
            {regionOpts.map((r) => (
              <option key={r}>{r}</option>
            ))}
          </Select>
        </Field>
        <Field label="实例" className="sm:col-span-2" hint={instances && !usable.length ? '这个区域没有实例' : undefined}>
          <Select className="select" value={inst} onChange={(e) => setInst(e.target.value)} disabled={!instances}>
            <option value="">{instances ? '选择实例…' : '加载中…'}</option>
            {usable.map((i) => (
              <option key={i.id} value={i.id}>
                {i.display_name} {i.public_ip ? `· ${i.public_ip}` : ''} {i.lifecycle_state !== 'RUNNING' ? `（${i.lifecycle_state}）` : ''}
              </option>
            ))}
          </Select>
        </Field>
      </div>
    </Dialog>
  )
}
