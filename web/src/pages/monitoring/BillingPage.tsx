import { useEffect, useMemo, useState } from 'react'
import { AlertTriangle, CheckCircle2, CreditCard, RefreshCw, ShieldAlert, Wallet } from 'lucide-react'
import { api } from '../../api'
import { useApp } from '../../app/store'
import { useAsync } from '../../lib/hooks'
import { href } from '../../lib/router'
import { Badge, EmptyState, ErrorBanner, ErrorsBanner, PageHeader, Section } from '../../ui/bits'
import { Select } from '../../ui/Select'

export function BillingPage() {
  const app = useApp()
  const fu = useAsync(() => api.fleetUsage(), [])
  const [typeFilter, setTypeFilter] = useState<'ALL' | 'ALERT' | 'TRIAL' | 'PAYG' | 'FREE'>('ALL')

  useEffect(() => {
    if (!app.fleet && !app.fleetLoading && app.accounts.length) app.reloadFleet(true)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [app.accounts.length])

  const risksByAccount = useMemo(() => {
    const m = new Map<string, string[]>()
    for (const item of app.fleet?.accounts ?? []) {
      if (item.audit?.billing_risks?.length) m.set(item.account.id, item.audit.billing_risks)
    }
    return m
  }, [app.fleet])

  const scoped = useMemo(
    () =>
      (fu.data ?? [])
        .filter((u) => app.scopedIds.includes(u.account_id))
        .map((u) => ({ ...u, risks: risksByAccount.get(u.account_id) ?? [] })),
    [fu.data, app.scopedIds, risksByAccount],
  )

  const rows = useMemo(() => {
    return scoped
      .filter((u) => {
        if (typeFilter === 'ALERT') return (!u.error && u.total_cost > 0) || u.risks.length > 0
        if (typeFilter === 'TRIAL') return u.account_type === 'TRIAL'
        if (typeFilter === 'PAYG') return u.account_type === 'PAYG' || u.account_type === 'PAID'
        if (typeFilter === 'FREE') return u.account_type === 'FREE'
        return true
      })
      .sort((a, b) => {
        const score = (x: typeof a) => (x.total_cost > 0 ? 3 : x.risks.length > 0 ? 2 : x.error ? 1 : 0)
        return score(b) - score(a) || b.total_cost - a.total_cost
      })
  }, [scoped, typeFilter])

  const okRows = scoped.filter((u) => !u.error)
  const totalCost = okRows.reduce((s, u) => s + u.total_cost, 0)
  const billedCount = okRows.filter((u) => u.total_cost > 0).length
  const riskOnlyCount = scoped.filter((u) => u.total_cost === 0 && u.risks.length > 0).length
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
        description={`${month} 重点监控「是否出账单」以及「是否存在超免费额度风险」。OCI Usage API 账单通常有 12–24 小时延迟，因此同时结合实时资源规格审计做双重兜底。`}
        actions={
          <>
            <Select className="select input-sm w-auto" value={typeFilter} onChange={(e) => setTypeFilter(e.target.value as typeof typeFilter)}>
              <option value="ALL">全部账号 ({scoped.length})</option>
              <option value="ALERT">出账单 / 有风险 ({billedCount + riskOnlyCount})</option>
              <option value="TRIAL">30 天试用 ({scoped.filter((u) => u.account_type === 'TRIAL').length})</option>
              <option value="PAYG">PAYG 付费 ({scoped.filter((u) => u.account_type === 'PAYG' || u.account_type === 'PAID').length})</option>
              <option value="FREE">永久免费 ({scoped.filter((u) => u.account_type === 'FREE').length})</option>
            </Select>
            <button
              className="btn"
              onClick={() => {
                fu.reload()
                app.reloadFleet(true)
              }}
              disabled={fu.loading}
            >
              <RefreshCw className={fu.loading ? 'animate-spin' : ''} /> 刷新对账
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

      {fu.data && scoped.length > 0 && (
        <div
          className={`mb-4 flex items-center gap-3 rounded-xl border px-4 py-3 text-[13px] ${
            billedCount > 0
              ? 'border-bad/30 bg-bad-soft text-bad'
              : riskOnlyCount > 0
                ? 'border-warn/30 bg-warn-soft text-warn'
                : 'border-good/30 bg-good-soft text-good'
          }`}
        >
          {billedCount > 0 ? (
            <>
              <ShieldAlert className="h-4 w-4 flex-none" />
              <span>
                <b>已出账单告警：</b>本月共有 <b>{billedCount}</b> 个账号产生消费，合计 <b>{totalCost.toFixed(2)} {currency}</b>，请立即核对下方服务明细。
              </span>
            </>
          ) : riskOnlyCount > 0 ? (
            <>
              <AlertTriangle className="h-4 w-4 flex-none" />
              <span>
                <b>暂未出账（0.00 {currency}），但存在计费风险：</b>检测到 <b>{riskOnlyCount}</b> 个账号有超出 Always Free 额度的资源（OCI 出账有延迟，建议立即处理）。
              </span>
            </>
          ) : (
            <>
              <CheckCircle2 className="h-4 w-4 flex-none" />
              <span>
                <b>全部安全：</b>当前范围内 {okRows.length} 个账号本月均未出账单（<b>0.00 {currency}</b>），且未检测到超免费额度的计费风险。
              </span>
            </>
          )}
        </div>
      )}

      <div className="mb-4 grid grid-cols-1 gap-3 sm:grid-cols-3">
        <div className="card p-4">
          <div className="flex items-center gap-1.5 text-[12px] font-semibold text-ink-2">
            <Wallet className="h-3.5 w-3.5 text-ink-3" /> 本月已出账单（{month}）
          </div>
          <div className={`font-display mt-2 text-[28px] font-semibold leading-none tabular-nums ${totalCost > 0 ? 'text-bad' : 'text-good'}`}>
            {totalCost.toFixed(2)} <span className="text-[15px] font-normal text-ink-3">{currency}</span>
          </div>
          <div className="mt-1.5 text-[12px] text-ink-3">{billedCount === 0 ? '0 个账号出账单' : `${billedCount} 个账号已产生费用`}</div>
        </div>

        <div className="card p-4">
          <div className="flex items-center gap-1.5 text-[12px] font-semibold text-ink-2">
            <CreditCard className="h-3.5 w-3.5 text-ink-3" /> 实时超限风险账号
          </div>
          <div className={`font-display mt-2 text-[28px] font-semibold leading-none tabular-nums ${riskOnlyCount > 0 ? 'text-warn' : 'text-good'}`}>
            {riskOnlyCount} <span className="text-[15px] font-normal text-ink-3">/ {scoped.length}</span>
          </div>
          <div className="mt-1.5 text-[12px] text-ink-3">实时检测收费规格、超 4C/24G 或超 200G 存储</div>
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
          导入甲骨文云账号后，可在此统一核对是否出账单及是否存在超免费额度风险。
        </EmptyState>
      ) : (
        <Section title={`逐号对账明细（${rows.length}）`} pad={false}>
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
                  <th>对账结论</th>
                  <th>分服务账单 / 潜在计费风险</th>
                  <th className="text-right">本月已出金额</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((u) => {
                  const hasBill = !u.error && u.total_cost > 0
                  const hasRisk = u.risks.length > 0
                  return (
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
                      <td>
                        {u.error ? (
                          <Badge tone="neutral">查询失败</Badge>
                        ) : hasBill ? (
                          <Badge tone="bad" dot>已出账单</Badge>
                        ) : hasRisk ? (
                          <Badge tone="warn" dot>有计费风险</Badge>
                        ) : (
                          <Badge tone="good" dot>未出账单</Badge>
                        )}
                      </td>
                      <td className="text-[12px] text-ink-2">
                        <div className="flex flex-wrap gap-1.5">
                          {u.error && (
                            <span className="text-bad" title={u.error}>
                              Usage API 无权限或请求失败
                            </span>
                          )}
                          {u.items.map((it) => (
                            <Badge key={it.service} tone="bad">
                              {it.service}: {it.cost.toFixed(2)} {it.currency}
                            </Badge>
                          ))}
                          {u.risks.map((r, i) => (
                            <Badge key={i} tone="warn">
                              {r}
                            </Badge>
                          ))}
                          {!u.error && u.items.length === 0 && u.risks.length === 0 && (
                            <span className="text-ink-3">全部在 Always Free 额度内</span>
                          )}
                        </div>
                      </td>
                      <td className={`text-right font-semibold tabular-nums ${u.error ? 'text-ink-3' : hasBill ? 'text-bad' : 'text-good'}`}>
                        {u.error ? '—' : `${u.total_cost.toFixed(2)} ${u.currency || currency}`}
                      </td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
          )}
        </Section>
      )}
    </>
  )
}
