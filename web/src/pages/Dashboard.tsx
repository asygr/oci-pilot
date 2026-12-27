import { useEffect, useMemo } from 'react'
import { AlertTriangle, ArrowRight, Bell, CheckCircle2, HardDrive, LayoutDashboard, Plus, RefreshCw, Rocket, Server, ShieldAlert, Users, Wallet } from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import { api } from '../api'
import { useApp } from '../app/store'
import { fmtAgo } from '../lib/format'
import { byCurrency, isCharged, isCredit, moneyText } from '../lib/money'
import { asArray, useAsync, useInterval, useNow } from '../lib/hooks'
import { href, navigate } from '../lib/router'
import { Badge, Bar, EmptyState, PageHeader, Section } from '../ui/bits'

function Tile({
  icon: Icon,
  label,
  value,
  unit,
  sub,
  tone,
  onClick,
}: {
  icon: LucideIcon
  label: string
  value: string
  unit?: string
  sub?: string
  tone?: 'good' | 'warn' | 'bad'
  onClick?: () => void
}) {
  // Serf: the figure stays in ink; state is an icon + words in the foot line.
  const StateIcon = tone === 'good' ? CheckCircle2 : tone ? AlertTriangle : null
  const iconColor = tone === 'good' ? 'text-good' : tone === 'warn' ? 'text-warn' : 'text-bad'
  return (
    <button type="button" onClick={onClick} className="card group p-4 text-left transition-colors hover:border-line-strong">
      <div className="flex items-center justify-between text-[12px] font-semibold text-ink-2">
        <span className="flex items-center gap-1.5">
          <Icon className="h-3.5 w-3.5 text-ink-3" /> {label}
        </span>
        <ArrowRight className="h-3.5 w-3.5 text-ink-3 opacity-0 transition-opacity group-hover:opacity-100" />
      </div>
      <div className="font-display mt-2.5 text-[30px] font-semibold leading-none text-ink">
        {value}
        {unit && <span className="ml-1 font-sans text-[14px] font-medium text-ink-3">{unit}</span>}
      </div>
      {sub && (
        <div className="mt-1.5 flex items-center gap-1 text-[12px] text-ink-3">
          {StateIcon && <StateIcon className={`h-3.5 w-3.5 flex-none ${iconColor}`} />}
          {sub}
        </div>
      )}
    </button>
  )
}

export function Dashboard() {
  const app = useApp()
  const now = useNow(15000)
  const { fleet, fleetLoading } = app

  useEffect(() => {
    if (!fleet && !fleetLoading && app.accounts.length) app.reloadFleet(true)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [app.accounts.length])

  const jobs = useAsync(() => api.listGrabJobs(), [])
  const usage = useAsync(() => (app.accounts.length ? api.fleetUsage() : Promise.resolve([])), [app.accounts.length])
  const todo = useAsync(() => api.todo().catch(() => null), [app.accounts.length])
  useInterval(() => jobs.reload(true), 5000)
  useInterval(() => todo.reload(true), 15000)

  const goScoped = (path: string) => {
    app.setScope('ALL')
    navigate(path)
  }

  const attention = useMemo(() => {
    const runningJobs = new Set((jobs.data ?? []).filter((j) => j.status === 'RUNNING').map((j) => j.account_id))
    const out: { key: string; tone: 'bad' | 'warn' | 'info'; icon: LucideIcon; title: string; sub: string; action: string; run: () => void }[] = []
    const known = asArray(todo.data?.items)
    for (const t of known)
      out.push({ key: t.id, tone: t.level, icon: t.level === 'info' ? Bell : AlertTriangle, title: t.title, sub: t.detail, action: t.action, run: () => navigate(t.link) })
    for (const { account: a, health: h, audit } of fleet?.accounts ?? []) {
      const name = a.tenancy_name || a.name
      const to = `/identity/accounts/${encodeURIComponent(a.id)}`
      if (h.status !== 'ALIVE' && !known.some((t) => t.id === `key:${a.id}`))
        out.push({ key: `h${a.id}`, tone: h.status === 'RATE_LIMITED' ? 'warn' : 'bad', icon: ShieldAlert, title: `${name} ${{ RATE_LIMITED: '被限流', AUTH_FAILED: '的 API 密钥已失效', ERROR: '连接失败' }[h.status] ?? h.status}`, sub: h.message, action: h.status === 'AUTH_FAILED' ? '更换密钥' : '查看', run: () => navigate(h.status === 'AUTH_FAILED' ? `${to}?edit=key` : to) })
      if (a.account_type === 'TRIAL' && a.trial_days_left != null && a.trial_days_left <= 5)
        out.push({
          key: `t${a.id}`,
          tone: a.trial_days_left <= 2 ? 'bad' : 'warn',
          icon: AlertTriangle,
          title: `${name} 30 天试用期剩余 ${a.trial_days_left} 天`,
          sub: '到期前清理收费资源',
          action: '查看账单',
          run: () => navigate('/monitoring/billing'),
        })
      const costRow = (usage.data ?? []).find((u) => u.account_id === a.id && isCharged(u))
      if (costRow)
        out.push({
          key: `c${a.id}`,
          tone: 'warn',
          icon: Wallet,
          title: `${name} 本月已产生费用 ${costRow.total_cost.toFixed(2)} ${costRow.currency}`,
          sub: costRow.items.map((i) => `${i.service} ${i.cost.toFixed(2)}`).join(' · '),
          action: '看账单',
          run: () => navigate('/monitoring/billing'),
        })
      if (!audit) continue
      if (audit.billing_risks?.length)
        out.push({
          key: `br${a.id}`,
          tone: 'bad',
          icon: Wallet,
          title: `${name} 有 ${audit.billing_risks.length} 项超出免费额度`,
          sub: audit.billing_risks.join(' · '),
          action: '去对账',
          run: () => navigate('/monitoring/billing'),
        })
      if (audit.orphaned_volumes_count > 0)
        out.push({
          key: `o${a.id}`,
          tone: 'warn',
          icon: HardDrive,
          title: `${name} 有 ${audit.orphaned_volumes_count} 个孤立引导卷`,
          sub: `已用 ${audit.boot_volume_gb_used} / ${audit.boot_volume_gb_limit} GB 免费存储`,
          action: '清理',
          run: () => {
            app.setScope(a.id)
            navigate('/storage/boot-volumes?orphaned=1')
          },
        })
      else if (audit.boot_volume_gb_used >= audit.boot_volume_gb_limit * 0.9)
        out.push({ key: `s${a.id}`, tone: 'warn', icon: HardDrive, title: `${name} 存储接近免费上限`, sub: `${audit.boot_volume_gb_used} / ${audit.boot_volume_gb_limit} GB`, action: '查看', run: () => navigate(to) })
      const free = audit.arm_ocpus_limit - audit.arm_ocpus_used
      if (h.status === 'ALIVE' && free >= 1 && !runningJobs.has(a.id))
        out.push({
          key: `a${a.id}`,
          tone: 'info',
          icon: Rocket,
          title: `${name} 还有 ${free}C / ${audit.arm_memory_gb_limit - audit.arm_memory_gb_used}G ARM 额度未使用`,
          sub: '没有正在运行的抢机任务',
          action: '开抢',
          run: () => navigate(`/compute/grabber?create=1&accounts=${encodeURIComponent(a.id)}`),
        })
    }
    const rank = { bad: 0, warn: 1, info: 2 }
    return out.sort((x, y) => rank[x.tone] - rank[y.tone])
  }, [fleet, jobs.data, usage.data, todo.data, app])

  const regions = useMemo(() => {
    if (!fleet) return []
    const m = new Map<string, { accounts: number; running: number }>()
    for (const { account, audit } of fleet.accounts) {
      const r = m.get(account.region) ?? { accounts: 0, running: 0 }
      r.accounts++
      r.running += audit?.running_instances ?? 0
      m.set(account.region, r)
    }
    return Array.from(m.entries()).sort((a, b) => b[1].accounts - a[1].accounts)
  }, [fleet])

  if (app.accountsLoaded && app.accounts.length === 0) {
    return (
      <>
        <PageHeader icon={LayoutDashboard} title="概览" />
        <EmptyState
          icon={Users}
          title="先导入一个云账号"
          action={
            <a className="btn btn-primary" href={href('/identity/accounts?import=1')}>
              <Plus /> 导入账号
            </a>
          }
        >
          导入 API 签名密钥后，就能在这里看到所有账号的健康状态、免费额度和实例。
        </EmptyState>
      </>
    )
  }

  const s = fleet?.summary
  const bad = fleet ? fleet.accounts.filter((a) => a.health.status !== 'ALIVE').length : 0
  const okUsage = (usage.data ?? []).filter((u) => !u.error)
  const monthSums = byCurrency(okUsage.filter(isCharged))
  const monthCredit = moneyText(byCurrency(okUsage.filter(isCredit)))
  const maxRegion = Math.max(1, ...regions.map(([, r]) => r.accounts))
  const recentJobs = [...(jobs.data ?? [])].sort((a, b) => (a.status === 'RUNNING' ? -1 : 0) - (b.status === 'RUNNING' ? -1 : 0) || b.started_at.localeCompare(a.started_at)).slice(0, 6)

  return (
    <>
      <PageHeader
        icon={LayoutDashboard}
        title="概览"
        description={
          fleetLoading && !fleet
            ? '正在并发巡检全部账号…'
            : app.fleetAt
              ? `全部 ${app.accounts.length} 个账号 · 巡检于 ${fmtAgo(new Date(app.fleetAt).toISOString(), now)}`
              : undefined
        }
        actions={
          <>
            <button className="btn" onClick={() => app.reloadFleet()} disabled={fleetLoading}>
              <RefreshCw className={fleetLoading ? 'animate-spin' : ''} /> {fleetLoading ? '巡检中…' : '巡检全部'}
            </button>
            <button className="btn btn-primary" onClick={() => navigate('/compute/grabber?create=1')}>
              <Rocket /> 创建抢机任务
            </button>
          </>
        }
      />

      <div className="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-6">
        {s ? (
          <>
            <Tile icon={Users} label="账号" value={`${s.alive_accounts} / ${s.total_accounts}`} tone={bad ? 'bad' : 'good'} sub={bad ? `${bad} 个异常` : '全部正常'} onClick={() => navigate(bad ? '/identity/accounts?status=issue' : '/identity/accounts')} />
            <Tile icon={Server} label="运行中实例" value={`${s.running_instances}`} sub={`共 ${s.total_instances} 台`} onClick={() => goScoped('/compute/instances')} />
            <Tile icon={Wallet} label="本月账单" value={usage.data ? (monthSums[0]?.[1] ?? 0).toFixed(2) : '—'} unit={monthSums[0]?.[0]} tone={usage.data ? (monthSums.length ? 'warn' : 'good') : undefined} sub={usage.data ? (monthSums.length > 1 ? `另有 ${moneyText(monthSums.slice(1))}` : monthSums.length ? '本月有费用产生' : monthCredit ? `${monthCredit} 由试用额度抵扣` : '没有产生费用') : '加载中…'} onClick={() => navigate('/monitoring/billing')} />
            <Tile icon={Rocket} label="ARM 可用额度" value={`${s.arm_ocpus_free}C / ${s.arm_memory_gb_free}G`} sub="全部账号合计" onClick={() => navigate('/identity/accounts?quota=arm')} />
            <Tile icon={HardDrive} label="孤立引导卷" value={String(s.orphaned_volumes)} tone={s.orphaned_volumes ? 'warn' : undefined} sub="占用免费存储" onClick={() => goScoped('/storage/boot-volumes?orphaned=1')} />
            <Tile icon={Rocket} label="抢机中" value={String(s.active_grab_jobs)} sub="后台任务" onClick={() => navigate('/compute/grabber')} />
          </>
        ) : (
          Array.from({ length: 6 }, (_, i) => <div key={i} className="card h-[92px] animate-pulse" />)
        )}
      </div>

      <div className="mt-4 grid grid-cols-1 gap-4 xl:grid-cols-5">
        <div className="min-w-0 xl:col-span-3">
          <Section title={`需要处理${attention.length ? `（${attention.length}）` : ''}`} pad={false}>
            {!fleet && attention.length === 0 ? (
              <div className="space-y-2 p-4">
                {[0, 1, 2].map((i) => (
                  <div key={i} className="h-10 animate-pulse rounded bg-surface-3" />
                ))}
              </div>
            ) : attention.length === 0 ? (
              <div className="flex items-center gap-2 px-4 py-10 justify-center text-ink-3">
                <CheckCircle2 className="h-4 w-4 text-good" /> 一切正常，没有需要处理的事项
              </div>
            ) : (
              <ul className="max-h-[420px] overflow-y-auto">
                {attention.map((it) => {
                  const Icon = it.icon
                  return (
                    <li key={it.key} className="flex items-center gap-3 border-b border-line px-4 py-2.5 last:border-b-0">
                      <span
                        className={`flex h-7 w-7 flex-none items-center justify-center rounded-md ${
                          it.tone === 'bad' ? 'bg-bad-soft text-bad' : it.tone === 'warn' ? 'bg-warn-soft text-warn' : 'bg-accent-soft text-accent'
                        }`}
                      >
                        <Icon className="h-3.5 w-3.5" />
                      </span>
                      <span className="min-w-0 flex-1">
                        <span className="block truncate font-medium">{it.title}</span>
                        <span className="block truncate text-[12px] text-ink-3">{it.sub}</span>
                      </span>
                      <button className="btn btn-sm" onClick={it.run}>
                        {it.action}
                      </button>
                    </li>
                  )
                })}
              </ul>
            )}
          </Section>
        </div>

        <div className="min-w-0 space-y-4 xl:col-span-2">
          <Section
            title="抢机任务"
            actions={
              <a className="link text-[12px]" href={href('/compute/grabber')}>
                全部任务
              </a>
            }
            pad={false}
          >
            {recentJobs.length === 0 ? (
              <p className="px-4 py-8 text-center text-ink-3">{jobs.loading ? '加载中…' : '没有任务'}</p>
            ) : (
              <ul>
                {recentJobs.map((j) => (
                  <li key={j.id} className="flex items-center gap-3 border-b border-line px-4 py-2 last:border-b-0">
                    <span className="min-w-0 flex-1">
                      <span className="block truncate font-medium">{j.account_name}</span>
                      <span className="block truncate text-[12px] text-ink-3">
                        {j.ocpus}C/{j.memory_in_gbs}G · 第 {j.attempts} 次 · {j.public_ip ?? j.region}
                      </span>
                    </span>
                    <Badge tone={j.status === 'RUNNING' ? 'info' : j.status === 'SUCCEEDED' ? 'good' : j.status === 'FAILED' ? 'bad' : 'neutral'} dot pulse={j.status === 'RUNNING'}>
                      {{ RUNNING: '运行中', QUEUED: '排队中', SUCCEEDED: '已成功', FAILED: '失败', STOPPED: '已停止' }[j.status]}
                    </Badge>
                  </li>
                ))}
              </ul>
            )}
          </Section>

          <Section title="区域分布">
            {regions.length === 0 ? (
              <p className="py-4 text-center text-ink-3">—</p>
            ) : (
              <ul className="space-y-2.5">
                {regions.map(([r, v]) => (
                  <li key={r}>
                    <div className="flex justify-between text-[12px]">
                      <span className="font-medium">{r}</span>
                      <span className="text-ink-3">
                        {v.accounts} 个账号 · {v.running} 台运行
                      </span>
                    </div>
                    <Bar pct={(v.accounts / maxRegion) * 100} className="mt-1 h-1.5" />
                  </li>
                ))}
              </ul>
            )}
          </Section>
        </div>
      </div>

      {bad > 0 && fleet && (
        <p className="mt-4 flex items-center gap-1.5 text-[12px] text-ink-3">
          <AlertTriangle className="h-3.5 w-3.5 text-warn" />
          异常账号的额度和实例数据可能缺失，处理后重新巡检即可更新。
        </p>
      )}
    </>
  )
}
