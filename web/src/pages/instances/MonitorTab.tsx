import { useState } from 'react'
import { Activity, AlertTriangle, CheckCircle2, Cpu, HelpCircle, RefreshCw } from 'lucide-react'
import { FleetInstance } from '../../api'
import { api2, fmtBytes } from '../../api2'
import { errMsg, useAsync, useInterval } from '../../lib/hooks'
import { Badge, ErrorBanner } from '../../ui/bits'
import { LineChart } from '../../ui/LineChart'
import { useToast } from '../../ui/toast'

const RANGES = [
  ['1h', '1 小时'],
  ['6h', '6 小时'],
  ['24h', '24 小时'],
  ['7d', '7 天'],
  ['30d', '30 天'],
] as const

const pct = (v: number) => `${v.toFixed(v >= 10 ? 0 : 1)}%`
const rate = (v: number) => `${fmtBytes(v)}/s`
const gb = (mb: number) => String(Math.round((mb / 1024) * 10) / 10)
const uptime = (s: number) =>
  s >= 86400 ? `${Math.floor(s / 86400)} 天` : s >= 3600 ? `${Math.floor(s / 3600)} 小时` : `${Math.max(1, Math.floor(s / 60))} 分钟`

/** Serf KPI: serif figure in ink, unit in small sans. */
function Stat({ label, value, unit, sub }: { label: string; value: string; unit?: string; sub?: string }) {
  return (
    <div className="min-w-0">
      <div className="text-[12px] font-semibold text-ink-2">{label}</div>
      <div className="font-display mt-1.5 truncate text-[24px] font-semibold leading-none text-ink">
        {value}
        {unit && <span className="ml-1 font-sans text-[13px] font-medium text-ink-3">{unit}</span>}
      </div>
      {sub && <div className="mt-1 truncate text-[12px] text-ink-3">{sub}</div>}
    </div>
  )
}

export function MonitorTab({ inst }: { inst: FleetInstance }) {
  const toast = useToast()
  const [range, setRange] = useState('24h')
  const m = useAsync(() => api2.metrics(inst.account_id, inst.id, inst.region, range, inst.vnic_id), [inst.id, range])
  const idle = useAsync(() => api2.idleCheck(inst.account_id, inst.id, inst.region, inst.shape), [inst.id])
  const [enabling, setEnabling] = useState(false)
  // Tolerate a backend (or preview mock) that answers with something other than metrics.
  const d = m.data && Array.isArray(m.data.cpu) ? m.data : null
  const perSec = (pts: [number, number][]) => pts.map(([t, v]) => [t, v / (d?.interval_sec || 60)] as [number, number])
  const agentEmpty = d && !d.cpu.length
  // The oci-pilot agent on this machine, if any: works without Oracle's monitoring plugin (e.g. after a DD reinstall).
  const ag = useAsync(() => (inst.public_ip ? api2.agentMetrics(inst.public_ip, range) : Promise.resolve(null)), [inst.public_ip, range])
  useInterval(() => ag.reload(true), 15000)
  const own = ag.data?.agent && Array.isArray(ag.data.cpu) ? ag.data : null
  const [picked, setPicked] = useState<'cloud' | 'agent' | null>(null)
  const cloudEmpty = !m.loading && (!d || !d.cpu.length)
  const source = own ? (picked ?? (cloudEmpty ? 'agent' : 'cloud')) : 'cloud'
  const live = own?.agent?.metrics

  const IdleIcon = idle.data?.verdict === 'IDLE' ? AlertTriangle : idle.data?.verdict === 'OK' ? CheckCircle2 : HelpCircle
  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center gap-2">
        <div className="seg">
          {RANGES.map(([id, l]) => (
            <button key={id} type="button" aria-pressed={range === id} onClick={() => setRange(id)}>
              {l}
            </button>
          ))}
        </div>
        {own && (
          <div className="seg">
            <button type="button" aria-pressed={source === 'agent'} onClick={() => setPicked('agent')}>
              Agent
            </button>
            <button type="button" aria-pressed={source === 'cloud'} onClick={() => setPicked('cloud')}>
              云监控
            </button>
          </div>
        )}
        <button className="btn btn-sm" onClick={() => (m.reload(), idle.reload(), ag.reload())} disabled={m.loading}>
          <RefreshCw className={m.loading ? 'animate-spin' : ''} /> 刷新
        </button>
        <span className="text-[12px] text-ink-3">{source === 'agent' ? 'Agent 每 15 秒上报，按分钟汇总，保留 7 天' : '数据来自云监控，约有 1–5 分钟延迟'}</span>
      </div>

      {own?.agent && live && (
        <div className="rounded-lg border border-line bg-surface px-4 py-3">
          <div className="mb-2 flex flex-wrap items-center gap-2 text-[13px]">
            <Cpu className="h-4 w-4 text-ink-3" />
            <span className="font-semibold">Agent · {own.agent.name || live.hostname}</span>
            <Badge tone={own.agent.online ? 'good' : 'neutral'} dot>
              {own.agent.online ? '在线' : '离线'}
            </Badge>
            <span className="text-ink-3">
              {live.os} · {live.arch} · v{live.version}
            </span>
          </div>
          <div className="grid grid-cols-2 gap-4 sm:grid-cols-4">
            <Stat label="CPU" value={live.cpu_pct.toFixed(live.cpu_pct >= 10 ? 0 : 1)} unit="%" />
            <Stat
              label="内存"
              value={`${gb(live.mem_used_mb)} / ${gb(live.mem_total_mb)}`}
              unit="GB"
              sub={live.mem_total_mb ? `已用 ${pct((live.mem_used_mb / live.mem_total_mb) * 100)}` : undefined}
            />
            <Stat
              label="硬盘"
              value={`${live.disk_used_gb.toFixed(1)} / ${live.disk_total_gb.toFixed(1)}`}
              unit="GB"
              sub={live.disk_total_gb ? `已用 ${pct((live.disk_used_gb / live.disk_total_gb) * 100)}` : undefined}
            />
            <Stat label="已运行" value={uptime(live.uptime_sec).split(' ')[0]} unit={uptime(live.uptime_sec).split(' ')[1]} />
          </div>
        </div>
      )}

      {m.error && source === 'cloud' && <ErrorBanner error={m.error} onRetry={() => m.reload()} />}

      <div
        className={`flex items-start gap-3 rounded-lg border px-4 py-3 ${
          idle.data?.verdict === 'IDLE' ? 'border-warn/40 bg-warn-soft' : 'border-line bg-surface'
        }`}
      >
        <IdleIcon
          className={`mt-0.5 h-4 w-4 flex-none ${idle.data?.verdict === 'IDLE' ? 'text-warn' : idle.data?.verdict === 'OK' ? 'text-good' : 'text-ink-3'}`}
        />
        <div className="text-[13px]">
          <div className="font-semibold">
            闲置回收检测：{idle.loading ? '检测中…' : idle.data?.verdict === 'IDLE' ? '有被回收的风险' : idle.data?.verdict === 'OK' ? '正常' : '无法判断'}
          </div>
          <div className="text-ink-2">{idle.data?.note ?? (idle.error ? errMsg(idle.error) : '')}</div>
          {own && own.week.cpu_p95 != null && (
            <div className="text-ink-2">
              Agent 实测（近 {own.week.hours >= 24 ? `${Math.floor(own.week.hours / 24)} 天` : `${Math.max(1, Math.round(own.week.hours))} 小时`}，P95）：CPU{' '}
              {pct(own.week.cpu_p95)}，内存 {pct(own.week.mem_p95 ?? 0)}
            </div>
          )}
          <div className="mt-0.5 text-[12px] text-ink-3">
            Always Free 实例在 7 天内 CPU（95 百分位）低于 20%{inst.shape.includes('A1') ? '、且内存低于 20%' : ''} 时可能被云厂商回收。按量付费账号不受此限制。
          </div>
        </div>
      </div>

      {agentEmpty && d?.agent_note && source === 'cloud' && (
        <div className="flex flex-wrap items-center gap-3 rounded-lg border border-line bg-surface-2 px-4 py-3 text-[13px]">
          <Activity className="h-4 w-4 flex-none text-ink-3" />
          <span className="min-w-0 flex-1 text-ink-2">
            {d.agent_note}
            {!own && '（也可以在「更多操作 → 安装 Agent」装上我们的 Agent，这里就会显示它上报的数据）'}
          </span>
          {d.agent_note.includes('一键开启') && (
            <button
              className="btn btn-sm"
              disabled={enabling}
              onClick={async () => {
                setEnabling(true)
                try {
                  await api2.enableMonitoring(inst.account_id, inst.id, inst.region)
                  toast('已开启监控插件，几分钟后开始有数据')
                } catch (e) {
                  toast(errMsg(e), { isErr: true })
                } finally {
                  setEnabling(false)
                }
              }}
            >
              开启监控插件
            </button>
          )}
        </div>
      )}

      {source === 'agent' && own ? (
        <div className="grid grid-cols-1 gap-4 xl:grid-cols-2">
          <LineChart
            title="CPU 使用率"
            series={[{ name: 'CPU', color: 'var(--series-1)', points: own.cpu }]}
            format={pct}
            yMax={100}
            intervalSec={own.interval_sec}
            empty="还没有数据，Agent 上线后每分钟一个点"
          />
          <LineChart
            title="内存使用率"
            series={[{ name: '内存', color: 'var(--series-1)', points: own.memory }]}
            format={pct}
            yMax={100}
            intervalSec={own.interval_sec}
            empty="还没有数据"
          />
          <LineChart
            title="网络吞吐"
            series={[
              { name: '入站', color: 'var(--series-1)', points: own.net_in },
              { name: '出站', color: 'var(--series-2)', points: own.net_out },
            ]}
            format={rate}
            intervalSec={own.interval_sec}
            empty="还没有数据"
          />
          <LineChart
            title="硬盘使用率"
            series={[{ name: '硬盘', color: 'var(--series-1)', points: own.disk }]}
            format={pct}
            yMax={100}
            intervalSec={own.interval_sec}
            empty="还没有数据"
          />
        </div>
      ) : (
        <div className="grid grid-cols-1 gap-4 xl:grid-cols-2">
          <LineChart
            title="CPU 使用率"
            series={[{ name: 'CPU', color: 'var(--series-1)', points: d?.cpu ?? [] }]}
            format={pct}
            yMax={100}
            intervalSec={d?.interval_sec ?? 300}
            empty={m.loading ? '加载中…' : '没有 CPU 数据'}
          />
          <LineChart
            title="内存使用率"
            series={[{ name: '内存', color: 'var(--series-1)', points: d?.memory ?? [] }]}
            format={pct}
            yMax={100}
            intervalSec={d?.interval_sec ?? 300}
            empty={m.loading ? '加载中…' : '没有内存数据'}
          />
          <LineChart
            title="网络吞吐"
            series={[
              { name: '入站', color: 'var(--series-1)', points: perSec(d?.net_in ?? []) },
              { name: '出站', color: 'var(--series-2)', points: perSec(d?.net_out ?? []) },
            ]}
            format={rate}
            intervalSec={d?.interval_sec ?? 300}
            empty={m.loading ? '加载中…' : '没有网络数据'}
          />
          <LineChart
            title="磁盘吞吐"
            series={[
              { name: '读', color: 'var(--series-1)', points: d?.disk_read ?? [] },
              { name: '写', color: 'var(--series-2)', points: d?.disk_write ?? [] },
            ]}
            format={rate}
            intervalSec={d?.interval_sec ?? 300}
            empty={m.loading ? '加载中…' : '没有磁盘数据'}
          />
        </div>
      )}
      {source === 'cloud' && d && (d.net_in.length > 0 || d.net_out.length > 0) && (
        <p className="text-[12px] text-ink-3">
          所选时段合计：入站 {fmtBytes(d.net_in.reduce((a, p) => a + p[1], 0))}，出站 {fmtBytes(d.net_out.reduce((a, p) => a + p[1], 0))}。
        </p>
      )}
    </div>
  )
}
