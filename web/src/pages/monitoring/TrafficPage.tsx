import { useMemo, useState } from 'react'
import { Gauge, RefreshCw, Wallet } from 'lucide-react'
import { freshly } from '../../api'
import { api2 } from '../../api2'
import { useApp } from '../../app/store'
import { errMsg, useAsync } from '../../lib/hooks'
import { href } from '../../lib/router'
import { Bar, ErrorBanner, ErrorsBanner, PageHeader, Section } from '../../ui/bits'
import { Select } from '../../ui/Select'
import { useToast } from '../../ui/toast'
import { instPath } from '../instances/actions'

const FREE_TB = 10
/** Traffic is billed in decimal units: 1 TB = 1000 GB. */
const fmtTraffic = (n: number) => (n >= 1e12 ? `${(n / 1e12).toFixed(2)} TB` : n >= 1e9 ? `${(n / 1e9).toFixed(2)} GB` : `${(n / 1e6).toFixed(1)} MB`)

export function TrafficPage() {
  const app = useApp()
  const toast = useToast()
  const fe = useAsync(() => api2.fleetEgress(), [])
  const [accFilter, setAccFilter] = useState('ALL')
  const [retryingIds, setRetryingIds] = useState<string[]>([])

  const retryOne = async (accountId: string) => {
    setRetryingIds((prev) => (prev.includes(accountId) ? prev : [...prev, accountId]))
    try {
      const res = await freshly(() => api2.fleetEgress(accountId))
      const updated = res.find((x) => x.account_id === accountId)
      fe.setData((prev) => (prev && updated ? prev.map((x) => (x.account_id === accountId ? updated : x)) : res))
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setRetryingIds((prev) => prev.filter((id) => id !== accountId))
    }
  }

  const scopedRows = useMemo(
    () => (fe.data ?? []).filter((a) => app.scopedIds.includes(a.account_id)),
    [fe.data, app.scopedIds],
  )
  const effectiveAcc = accFilter !== 'ALL' && scopedRows.some((a) => a.account_id === accFilter) ? accFilter : 'ALL'
  const rows = useMemo(
    () => (effectiveAcc === 'ALL' ? scopedRows : scopedRows.filter((a) => a.account_id === effectiveAcc)),
    [scopedRows, effectiveAcc],
  )
  const total = rows.reduce((s, a) => s + a.total_bytes, 0)
  const monthStart = rows.flatMap((a) => a.regions)[0]?.month_start

  return (
    <>
      <PageHeader
        icon={Gauge}
        title="流量"
        description={`本月（${monthStart ? monthStart.slice(0, 10) : '月初'} 起，UTC）各账号的出站流量。Always Free 每账号每月 ${FREE_TB} TB 免费出站，超出按量计费；账号合计以 Oracle 的计费用量为准（约有数小时延迟），各实例的数字来自云监控，加起来会略少。`}
        actions={
          <>
            {scopedRows.length > 1 && (
              <Select className="select input-sm w-auto" value={effectiveAcc} onChange={(e) => setAccFilter(e.target.value)} aria-label="按账号筛选">
                <option value="ALL">全部账号 ({scopedRows.length})</option>
                {scopedRows.map((a) => (
                  <option key={a.account_id} value={a.account_id}>
                    {a.account_name}
                  </option>
                ))}
              </Select>
            )}
            <a className="btn" href={href('/monitoring/billing')}>
              <Wallet /> 本月账单
            </a>
            <button className="btn" onClick={() => fe.reload()} disabled={fe.loading}>
              <RefreshCw className={fe.loading ? 'animate-spin' : ''} /> 刷新
            </button>
          </>
        }
      />
      {fe.error && <ErrorBanner error={fe.error} onRetry={() => fe.reload()} />}
      <ErrorsBanner
        errors={rows.filter((a) => a.error).map((a) => ({ account_id: a.account_id, error: a.error! }))}
        label={app.accountName}
        onRetry={() => fe.reload()}
        onRetryAccount={retryOne}
      />

      <div>
        <Section title={`合计 ${fmtTraffic(total)}`} pad={false}>
          {fe.loading && !fe.data ? (
            <div className="m-4 h-32 animate-pulse rounded bg-surface-3" />
          ) : rows.length === 0 ? (
            <p className="px-4 py-8 text-center text-ink-3">没有账号</p>
          ) : (
            <table className="tbl">
              <thead>
                <tr>
                  <th>账号 / 实例</th>
                  <th className="text-right">本月出站</th>
                  <th className="w-[38%]">占免费额度</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((a) => {
                  const pct = (a.total_bytes / (FREE_TB * 1e12)) * 100
                  const items = a.regions.flatMap((r) => r.items.map((i) => ({ ...i, region: r.region }))).sort((x, y) => y.bytes - x.bytes)
                  return [
                    <tr key={a.account_id} className="bg-surface-2">
                      <td className="font-medium">
                        {a.account_name}
                        {a.error && (
                          <span className="mt-0.5 flex items-center gap-2 text-[12px] font-normal text-bad">
                            <span>读取失败</span>
                            <button
                              type="button"
                              className="link text-[12px]"
                              disabled={retryingIds.includes(a.account_id)}
                              onClick={() => retryOne(a.account_id)}
                            >
                              {retryingIds.includes(a.account_id) ? '重试中…' : '重试'}
                            </button>
                          </span>
                        )}
                      </td>
                      <td className="text-right font-medium tabular-nums">{fmtTraffic(a.total_bytes)}
                        {a.billed_bytes == null && !a.error && <span className="block text-[11px] font-normal text-ink-3">计费用量读不到，按云监控</span>}
                      </td>
                      <td>
                        <div className="flex items-center gap-2">
                          <Bar pct={Math.max(pct, pct > 0 ? 0.5 : 0)} tone={pct >= 90 ? 'bad' : pct >= 70 ? 'warn' : 'accent'} className="h-1.5 flex-1" />
                          <span className="w-14 text-right text-[12px] tabular-nums text-ink-2">{pct < 0.01 && pct > 0 ? '<0.01' : pct.toFixed(2)}%</span>
                        </div>
                      </td>
                    </tr>,
                    ...items.map((i) => (
                      <tr key={i.vnic_id}>
                        <td className="pl-8">
                          {i.instance_id ? (
                            <a className="link" href={href(instPath({ account_id: a.account_id, id: i.instance_id }))}>
                              {i.instance_name ?? i.instance_id.slice(-8)}
                            </a>
                          ) : (
                            <span className="text-ink-3">已删除的网卡 …{i.vnic_id.slice(-6)}</span>
                          )}
                          <span className="ml-2 text-[12px] text-ink-3">{i.region}</span>
                        </td>
                        <td className="text-right tabular-nums text-ink-2">{fmtTraffic(i.bytes)}</td>
                        <td />
                      </tr>
                    )),
                  ]
                })}
              </tbody>
            </table>
          )}
        </Section>

      </div>
    </>
  )
}
