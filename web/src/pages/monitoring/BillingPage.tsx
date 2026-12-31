import { useEffect, useMemo, useState } from 'react'
import type { ReactNode } from 'react'
import { AlertTriangle, CheckCircle2, CreditCard, RefreshCw, Wallet } from 'lucide-react'
import { api, freshly } from '../../api'
import { useApp } from '../../app/store'
import { errMsg, useAsync } from '../../lib/hooks'
import { byCurrency, isCharged, isCredit, moneyText } from '../../lib/money'
import { href } from '../../lib/router'
import { Badge, EmptyState, ErrorBanner, PageHeader, Section } from '../../ui/bits'
import { Select } from '../../ui/Select'
import { useToast } from '../../ui/toast'

/** Serf tile foot: the state as an icon + words; the figure above stays in ink. */
function TileFoot({ tone, children }: { tone: 'good' | 'warn' | 'bad'; children: ReactNode }) {
  const Icon = tone === 'good' ? CheckCircle2 : AlertTriangle
  return (
    <div className="mt-1.5 flex items-center gap-1 text-[12px] text-ink-3">
      <Icon className={`h-3.5 w-3.5 flex-none ${tone === 'good' ? 'text-good' : tone === 'warn' ? 'text-warn' : 'text-bad'}`} />
      {children}
    </div>
  )
}

export function BillingPage() {
  const app = useApp()
  const toast = useToast()
  const fu = useAsync(() => api.fleetUsage(), [])
  const [typeFilter, setTypeFilter] = useState<'ALL' | 'ALERT' | 'TRIAL' | 'PAYG' | 'FREE'>('ALL')
  const [retryingIds, setRetryingIds] = useState<string[]>([])

  const retryOne = async (accountId: string) => {
    setRetryingIds((prev) => (prev.includes(accountId) ? prev : [...prev, accountId]))
    try {
      const res = await freshly(() => api.fleetUsage(accountId))
      const updated = res.find((x) => x.account_id === accountId)
      fu.setData((prev) => (prev && updated ? prev.map((x) => (x.account_id === accountId ? updated : x)) : res))
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setRetryingIds((prev) => prev.filter((id) => id !== accountId))
    }
  }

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
        if (typeFilter === 'ALERT') return isCharged(u) || u.risks.length > 0
        if (typeFilter === 'TRIAL') return u.account_type === 'TRIAL'
        if (typeFilter === 'PAYG') return u.account_type === 'PAYG' || u.account_type === 'PAID'
        if (typeFilter === 'FREE') return u.account_type === 'FREE'
        return true
      })
      .sort((a, b) => {
        const score = (x: typeof a) => (isCharged(x) ? 3 : x.risks.length > 0 ? 2 : x.error ? 1 : 0)
        return score(b) - score(a) || b.total_cost - a.total_cost
      })
  }, [scoped, typeFilter])

  const okRows = scoped.filter((u) => !u.error)
  const charged = okRows.filter(isCharged)
  const sums = byCurrency(charged)
  const billedCount = charged.length
  const credit = okRows.filter(isCredit)
  const riskOnlyCount = scoped.filter((u) => !isCharged(u) && u.risks.length > 0).length
  const month = scoped[0]?.month || new Date().toISOString().slice(0, 7)

  const trialAccounts = useMemo(
    () =>
      app.accounts
        .filter((a) => app.scopedIds.includes(a.id) && a.account_type === 'TRIAL')
        .sort((a, b) => (a.trial_days_left ?? 99) - (b.trial_days_left ?? 99)),
    [app.accounts, app.scopedIds],
  )

  const trialLeft = new Map(trialAccounts.filter((a) => a.trial_days_left != null).map((a) => [a.id, a.trial_days_left as number]))

  return (
    <>
      <PageHeader
        icon={Wallet}
        title="账单与费用"
        description={`${month} · 账单数据有 12–24 小时延迟`}
        actions={
          <>
            <Select className="select input-sm w-auto" value={typeFilter} onChange={(e) => setTypeFilter(e.target.value as typeof typeFilter)}>
              <option value="ALL">全部账号 ({scoped.length})</option>
              <option value="ALERT">有费用或风险 ({billedCount + riskOnlyCount})</option>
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
      <div className="mb-4 grid grid-cols-1 gap-3 sm:grid-cols-3">
        <div className="card p-4">
          <div className="flex items-center gap-1.5 text-[12px] font-semibold text-ink-2">
            <Wallet className="h-3.5 w-3.5 text-ink-3" /> 本月费用
          </div>
          <div className="font-display mt-2 text-[28px] font-semibold leading-none text-ink">
            {(sums[0]?.[1] ?? 0).toFixed(2)} <span className="font-sans text-[14px] font-medium text-ink-3">{[sums[0]?.[0], ...sums.slice(1).map((s) => `+ ${moneyText([s])}`)].filter(Boolean).join(' ')}</span>
          </div>
          <TileFoot tone={billedCount > 0 ? 'bad' : 'good'}>
            {billedCount === 0 ? '没有账号要付费' : `${billedCount} 个账号要付费`}
            {credit.length > 0 && `，另有 ${moneyText(byCurrency(credit))} 由试用额度抵扣`}
          </TileFoot>
        </div>

        <div className="card p-4">
          <div className="flex items-center gap-1.5 text-[12px] font-semibold text-ink-2">
            <CreditCard className="h-3.5 w-3.5 text-ink-3" /> 超额风险
          </div>
          <div className="font-display mt-2 text-[28px] font-semibold leading-none text-ink">
            {riskOnlyCount} <span className="font-sans text-[14px] font-medium text-ink-3">/ {scoped.length}</span>
          </div>
          <TileFoot tone={riskOnlyCount > 0 ? 'warn' : 'good'}>{riskOnlyCount > 0 ? '有收费规格或超出免费额度' : '都在免费额度内'}</TileFoot>
        </div>

        <div className="card p-4">
          <div className="flex items-center gap-1.5 text-[12px] font-semibold text-ink-2">
            <AlertTriangle className="h-3.5 w-3.5 text-ink-3" /> 试用中
          </div>
          <div className="font-display mt-2 text-[28px] font-semibold leading-none text-ink">{trialAccounts.length}</div>
          <div className="mt-1.5 text-[12px] text-ink-3">
            {trialAccounts.length === 0
              ? '没有试用中的账号'
              : `${trialAccounts[0].tenancy_name || trialAccounts[0].name} 最先到期，剩 ${trialAccounts[0].trial_days_left ?? '?'} 天`}
          </div>
        </div>
      </div>

      {!fu.loading && scoped.length === 0 ? (
        <EmptyState icon={Wallet} title="还没有账号">
          导入账号后在这里查看每月费用。
        </EmptyState>
      ) : (
        <Section title={`各账号（${rows.length}）`} pad={false}>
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
                  <th>状态</th>
                  <th>明细</th>
                  <th className="text-right">本月费用</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((u) => {
                  const hasBill = isCharged(u)
                  const onCredit = isCredit(u)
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
                          <Badge tone={(trialLeft.get(u.account_id) ?? 99) <= 3 ? 'bad' : 'info'}>
                            试用{trialLeft.has(u.account_id) ? ` 剩 ${trialLeft.get(u.account_id)} 天` : ''}
                          </Badge>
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
                          <Badge tone="bad" dot>有费用</Badge>
                        ) : onCredit ? (
                          <Badge tone="info" dot>试用抵扣</Badge>
                        ) : hasRisk ? (
                          <Badge tone="warn" dot>有风险</Badge>
                        ) : (
                          <Badge tone="good" dot>正常</Badge>
                        )}
                      </td>
                      <td className="text-[12px] text-ink-2">
                        <div className="flex flex-wrap gap-1.5">
                          {u.error && (
                            <span className="inline-flex items-center gap-1.5 text-bad" title={u.error}>
                              <span>{/HTTP 401|NotAuthenticated/.test(u.error) ? '账号认证失败' : /HTTP 404|NotAuthorized|HTTP 403/.test(u.error) ? '没有账单查询权限' : '查询失败'}</span>
                              <button
                                type="button"
                                className="link text-[12px]"
                                disabled={retryingIds.includes(u.account_id)}
                                onClick={() => retryOne(u.account_id)}
                              >
                                {retryingIds.includes(u.account_id) ? '重试中…' : '重试'}
                              </button>
                            </span>
                          )}
                          {u.items.map((it) => (
                            <Badge key={it.service} tone={hasBill ? 'bad' : 'neutral'}>
                              {it.service}: {it.cost.toFixed(2)} {it.currency}
                            </Badge>
                          ))}
                          {u.risks.map((r, i) => (
                            <Badge key={i} tone="warn">
                              {r}
                            </Badge>
                          ))}
                          {!u.error && u.items.length === 0 && u.risks.length === 0 && (
                            <span className="text-ink-3">—</span>
                          )}
                        </div>
                      </td>
                      <td className={`text-right font-semibold tabular-nums ${u.error ? 'text-ink-3' : hasBill ? 'text-ink' : 'text-ink-3'}`}>
                        {u.error ? '—' : `${u.total_cost.toFixed(2)} ${u.currency}`}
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
