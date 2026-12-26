import { useMemo, useState } from 'react'
import { AlertTriangle, CreditCard, RefreshCw, Wallet } from 'lucide-react'
import { api } from '../../api'
import { useApp } from '../../app/store'
import { useAsync } from '../../lib/hooks'
import { href } from '../../lib/router'
import { Badge, EmptyState, ErrorBanner, ErrorsBanner, PageHeader, Section } from '../../ui/bits'
import { Select } from '../../ui/Select'

export function BillingPage() {
  const app = useApp()
  const fu = useAsync(() => api.fleetUsage(), [])
  const [typeFilter, setTypeFilter] = useState<'ALL' | 'BILLED' | 'TRIAL' | 'PAYG' | 'FREE'>('ALL')

  const scoped = useMemo(
    () => (fu.data ?? []).filter((u) => app.scopedIds.includes(u.account_id)),
    [fu.data, app.scopedIds],
  )

  const rows = useMemo(() => {
    return scoped
      .filter((u) => {
        if (typeFilter === 'BILLED') return !u.error && u.total_cost > 0
        if (typeFilter === 'TRIAL') return u.account_type === 'TRIAL'
        if (typeFilter === 'PAYG') return u.account_type === 'PAYG' || u.account_type === 'PAID'
        if (typeFilter === 'FREE') return u.account_type === 'FREE'
        return true
      })
      .sort((a, b) => (b.error ? -1 : b.total_cost) - (a.error ? -1 : a.total_cost))
  }, [scoped, typeFilter])

  const okRows = scoped.filter((u) => !u.error)
  const totalCost = okRows.reduce((s, u) => s + u.total_cost, 0)
  const billedCount = okRows.filter((u) => u.total_cost > 0).length
  const currency = okRows.find((u) => u.currency)?.currency || 'USD'
  const month = scoped[0]?.month || new Date().toISOString().slice(0, 7)

  const trialAccounts = useMemo(
    () =>
      app.accounts
        .filter((a) => app.scopedIds.includes(a.id) && a.account_type === 'TRIAL')
        .sort((a, b) => (a.trial_days_left ?? 99) - (b.trial_days_left ?? 99)),
    [app.accounts, app.scopedIds],
  )

  return (
    <>
      <PageHeader
        icon={Wallet}
        title="账单与费用"
        description={`${month} 本月各账号的 OCI Usage API 消费明细（Always Free 资源为 0.00，超出免费额度或使用按量付费服务时会在此实时体现）。`}
        actions={
          <>
            <Select className="select input-sm w-auto" value={typeFilter} onChange={(e) => setTypeFilter(e.target.value as typeof typeFilter)}>
              <option value="ALL">全部账号 ({scoped.length})</option>
              <option value="BILLED">已产生费用 ({billedCount})</option>
              <option value="TRIAL">30 天试用 ({scoped.filter((u) => u.account_type === 'TRIAL').length})</option>
              <option value="PAYG">PAYG 付费 ({scoped.filter((u) => u.account_type === 'PAYG' || u.account_type === 'PAID').length})</option>
              <option value="FREE">永久免费 ({scoped.filter((u) => u.account_type === 'FREE').length})</option>
            </Select>
            <button className="btn" onClick={() => fu.reload()} disabled={fu.loading}>
              <RefreshCw className={fu.loading ? 'animate-spin' : ''} /> 刷新账单
            </button>
          </>
        }
      />

      {fu.error && <ErrorBanner error={fu.error} onRetry={() => fu.reload()} />}
      <ErrorsBanner
        errors={scoped.filter((u) => u.error).map((u) => ({ account_id: u.account_id, error: u.error! }))}
        label={app.accountName}
        onRetry={() => fu.reload()}
      />

      <div className="mb-4 grid grid-cols-1 gap-3 sm:grid-cols-3">
        <div className="card p-4">
          <div className="flex items-center gap-1.5 text-[12px] font-semibold text-ink-2">
            <Wallet className="h-3.5 w-3.5 text-ink-3" /> 本月总消费（{month}）
          </div>
          <div className={`font-display mt-2 text-[28px] font-semibold leading-none tabular-nums ${totalCost > 0 ? 'text-warn' : 'text-good'}`}>
            {totalCost.toFixed(2)} <span className="text-[15px] font-normal text-ink-3">{currency}</span>
          </div>
          <div className="mt-1.5 text-[12px] text-ink-3">{totalCost === 0 ? '所有正常账号本月均在免费额度内' : `共 ${billedCount} 个账号产生计费`}</div>
        </div>

        <div className="card p-4">
          <div className="flex items-center gap-1.5 text-[12px] font-semibold text-ink-2">
            <CreditCard className="h-3.5 w-3.5 text-ink-3" /> 产生费用账号
          </div>
          <div className={`font-display mt-2 text-[28px] font-semibold leading-none tabular-nums ${billedCount > 0 ? 'text-warn' : 'text-ink'}`}>
            {billedCount} <span className="text-[15px] font-normal text-ink-3">/ {okRows.length}</span>
          </div>
          <div className="mt-1.5 text-[12px] text-ink-3">按主区域 Usage API 汇总</div>
        </div>

        <div className="card p-4">
          <div className="flex items-center gap-1.5 text-[12px] font-semibold text-ink-2">
            <AlertTriangle className="h-3.5 w-3.5 text-ink-3" /> 30 天试用账号
          </div>
          <div className="font-display mt-2 text-[28px] font-semibold leading-none tabular-nums text-ink">{trialAccounts.length}</div>
          <div className="mt-1.5 text-[12px] text-ink-3">
            {trialAccounts.length === 0
              ? '当前范围无试用中账号'
              : `最近到期：${trialAccounts[0].tenancy_name || trialAccounts[0].name}（剩 ${trialAccounts[0].trial_days_left ?? '?'} 天）`}
          </div>
        </div>
      </div>

      {trialAccounts.length > 0 && (
        <div className="card mb-4 p-4">
          <div className="mb-2.5 text-[13px] font-semibold text-ink">30 天试用期倒计时</div>
          <div className="flex flex-wrap gap-2">
            {trialAccounts.map((a) => (
              <a
                key={a.id}
                href={href(`/identity/accounts/${encodeURIComponent(a.id)}`)}
                className="flex items-center gap-2 rounded-lg border border-line bg-surface-2 px-3 py-1.5 text-[12px] transition-colors hover:border-line-strong"
              >
                <span className="font-medium text-ink">{a.tenancy_name || a.name}</span>
                <Badge tone={a.trial_days_left != null && a.trial_days_left <= 3 ? 'bad' : a.trial_days_left != null && a.trial_days_left <= 7 ? 'warn' : 'info'}>
                  剩 {a.trial_days_left ?? '?'} 天
                </Badge>
              </a>
            ))}
          </div>
        </div>
      )}

      {!fu.loading && scoped.length === 0 ? (
        <EmptyState icon={Wallet} title="还没有账号">
          导入甲骨文云账号后，可在此统一查看每个账号本月的实际消费和分服务账单。
        </EmptyState>
      ) : (
        <Section title={`分账号账单明细（${rows.length}）`} pad={false}>
          {fu.loading && !fu.data ? (
            <div className="m-4 h-36 animate-pulse rounded bg-surface-3" />
          ) : rows.length === 0 ? (
            <p className="px-4 py-8 text-center text-ink-3">当前筛选条件下没有账号</p>
          ) : (
            <table className="tbl">
              <thead>
                <tr>
                  <th>账号</th>
                  <th>类型</th>
                  <th>分服务消费明细</th>
                  <th className="text-right">本月合计</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((u) => (
                  <tr key={u.account_id}>
                    <td className="font-medium">
                      <a className="link" href={href(`/identity/accounts/${encodeURIComponent(u.account_id)}`)}>
                        {u.account_name}
                      </a>
                    </td>
                    <td>
                      {u.account_type === 'FREE' ? (
                        <Badge tone="good">永久免费</Badge>
                      ) : u.account_type === 'TRIAL' ? (
                        <Badge tone="info">30 天试用</Badge>
                      ) : u.account_type === 'PAYG' || u.account_type === 'PAID' ? (
                        <Badge tone="info">PAYG</Badge>
                      ) : (
                        <Badge>未知</Badge>
                      )}
                    </td>
                    <td className="text-[12px] text-ink-2">
                      {u.error ? (
                        <span className="text-bad" title={u.error}>
                          查询失败（部分账号需开启 Usage 权限）
                        </span>
                      ) : u.items.length > 0 ? (
                        <div className="flex flex-wrap gap-1.5">
                          {u.items.map((it) => (
                            <Badge key={it.service} tone="neutral">
                              {it.service}: {it.cost.toFixed(2)} {it.currency}
                            </Badge>
                          ))}
                        </div>
                      ) : (
                        <span className="text-ink-3">无计费项（0 消费）</span>
                      )}
                    </td>
                    <td className={`text-right font-semibold tabular-nums ${u.error ? 'text-ink-3' : u.total_cost > 0 ? 'text-warn' : 'text-good'}`}>
                      {u.error ? '—' : `${u.total_cost.toFixed(2)} ${u.currency || currency}`}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </Section>
      )}
    </>
  )
}
