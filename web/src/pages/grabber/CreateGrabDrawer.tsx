import { useEffect, useMemo, useState } from 'react'
import { CheckCircle2, ChevronDown, ChevronRight, Rocket, Sparkles } from 'lucide-react'
import { api, GrabJobView, GrabMode, GrabSpec } from '../../api'
import { useApp, useFleet } from '../../app/store'
import { errMsg, useAsync } from '../../lib/hooks'
import { LOCAL_ORIGIN, PANEL_URL } from '../../lib/panel'
import { AgentCheckbox } from '../../ui/AgentCheckbox'
import { Field, SearchInput } from '../../ui/bits'
import { Drawer } from '../../ui/overlay'
import { useToast } from '../../ui/toast'
import { Select } from '../../ui/Select'
import { choiceIncomplete, choicePayload, NO_CHOICE, SshKeySelect, useKeyExport, useSshKeys } from '../../ui/SshKeySelect'

const PRESETS = [
  { id: 'a1-1', label: 'ARM 1C / 6G', shape: 'VM.Standard.A1.Flex', ocpus: 1, mem: 6 },
  { id: 'a1-2', label: 'ARM 2C / 12G', shape: 'VM.Standard.A1.Flex', ocpus: 2, mem: 12 },
  { id: 'a1-4', label: 'ARM 4C / 24G', shape: 'VM.Standard.A1.Flex', ocpus: 4, mem: 24 },
  { id: 'e2', label: 'AMD 1C / 1G', shape: 'VM.Standard.E2.1.Micro', ocpus: 1, mem: 1 },
]

export function CreateGrabDrawer({
  open,
  initialIds,
  onClose,
  onCreated,
}: {
  open: boolean
  initialIds?: string[]
  onClose: () => void
  onCreated?: () => void
}) {
  const { accounts, health, scope, scopedIds } = useApp()
  const fleet = useFleet(open)
  const toast = useToast()
  const [ids, setIds] = useState<string[]>([])
  const [q, setQ] = useState('')
  const [shape, setShape] = useState('VM.Standard.A1.Flex')
  const [ocpus, setOcpus] = useState(2)
  const [mem, setMem] = useState(12)
  const [disk, setDisk] = useState(50)
  const [name, setName] = useState('oci-arm-2c12g')
  const [nameTouched, setNameTouched] = useState(false)
  const [interval, setIntervalSec] = useState(40)
  const [jitter, setJitter] = useState(10)
  const [region, setRegion] = useState('')
  const [ads, setAds] = useState<string[]>([])
  const [fallback, setFallback] = useState<GrabSpec[]>([])
  const [postOpenPorts, setPostOpenPorts] = useState(true)
  const [postEnableIpv6, setPostEnableIpv6] = useState(false)
  // An agent can only phone home when the panel is reachable from the internet.
  const [autoAgent, setAutoAgent] = useState(!LOCAL_ORIGIN)
  const [queueAmd, setQueueAmd] = useState<0 | 1 | 2>(0)
  const [dependsOn, setDependsOn] = useState('')
  const [activeJobs, setActiveJobs] = useState<GrabJobView[]>([])

  useEffect(() => {
    if (!open) return
    setDependsOn('')
    api.listGrabJobs().then((list) => setActiveJobs(list.filter((j) => j.status === 'RUNNING' || j.status === 'QUEUED'))).catch(() => {})
  }, [open])
  const [os, setOs] = useState('Canonical Ubuntu')
  const [ssh, setSsh] = useState(NO_CHOICE)
  const sshKeys = useSshKeys(open)
  const exportKey = useKeyExport()
  const [cloudInit, setCloudInit] = useState('')
  const [advanced, setAdvanced] = useState(false)
  const [busy, setBusy] = useState(false)
  const [mode, setMode] = useState<GrabMode>('launch')
  const [tOcpus, setTOcpus] = useState(4)
  const [tMem, setTMem] = useState(24)
  const [step, setStep] = useState(false)
  const resize = mode === 'resize'

  useEffect(() => {
    if (!open) return
    setTouched(false)
    setIds(initialIds?.length ? initialIds : scope !== 'ALL' ? scopedIds : [])
    setQ('')
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open])

  useEffect(() => {
    const [c, g] = resize ? [tOcpus, tMem] : [ocpus, mem]
    if (!nameTouched) setName(shape.includes('A1') ? `oci-arm-${c}c${g}g` : `oci-amd-${c}c${g}g`)
  }, [shape, ocpus, mem, nameTouched, resize, tOcpus, tMem])

  const switchMode = (m: GrabMode) => {
    setMode(m)
    if (m === 'resize') {
      // 升降配: start small (most likely to have stock), aim for the free allowance.
      setShape('VM.Standard.A1.Flex')
      setOcpus(1)
      setMem(6)
      setTOcpus(2)
      setTMem(12)
    } else {
      setOcpus(2)
      setMem(12)
    }
  }

  // What Oracle offers for this shape, asked of the first chosen account.
  const osAcc = ids[0] ?? ''
  const oses = useAsync(() => (open && osAcc ? api.listOs(osAcc, shape, region || undefined) : Promise.resolve([])), [open, osAcc, shape, region])
  const osList = oses.data?.length ? (oses.data.includes(os) ? oses.data : [os, ...oses.data]) : Array.from(new Set([os, 'Canonical Ubuntu', 'Oracle Linux']))

  const audit = useMemo(() => new Map(fleet?.accounts.map((a) => [a.account.id, a.audit]) ?? []), [fleet])
  const armFree = (id: string) => {
    const a = audit.get(id)
    return a ? { c: Math.max(0, a.arm_ocpus_limit - a.arm_ocpus_used), g: Math.max(0, a.arm_memory_gb_limit - a.arm_memory_gb_used) } : null
  }

  const term = q.trim().toLowerCase()
  const list = accounts.filter((a) => !term || `${a.tenancy_name ?? ''} ${a.name} ${a.user_email ?? ''} ${a.region}`.toLowerCase().includes(term))
  const preset = PRESETS.find((p) => p.shape === shape && p.ocpus === ocpus && p.mem === mem)?.id

  // Smaller specs of the same shape are offered as automatic fallbacks.
  const fallbackOptions: GrabSpec[] = shape.includes('A1')
    ? [4, 3, 2, 1].filter((c) => c < ocpus).map((c) => ({ shape, ocpus: c, memory_in_gbs: c * 6 }))
    : []
  useEffect(() => {
    setFallback((f) => f.filter((x) => x.shape === shape && x.ocpus < ocpus))
  }, [shape, ocpus])
  const hasFb = (f: GrabSpec) => fallback.some((x) => x.ocpus === f.ocpus && x.memory_in_gbs === f.memory_in_gbs)

  // Regions selectable = union of subscribed regions of the chosen accounts.
  const regionOptions = Array.from(
    new Set(accounts.filter((a) => ids.includes(a.id)).flatMap((a) => (a.subscribed_regions?.length ? a.subscribed_regions : [a.region]))),
  ).sort()

  // What the account must have room for in the end.
  const [needC, needG] = resize ? [tOcpus, tMem] : [ocpus, mem]
  const overFree = shape.includes('A1')
    ? accounts.filter((a) => {
        const f = armFree(a.id)
        return ids.includes(a.id) && f && (f.c < needC || f.g < needG)
      })
    : []
  const hasRoom = (id: string) => {
    const f = armFree(id)
    const a = audit.get(id)
    if (health[id]?.status === 'AUTH_FAILED' || !f || !a) return false
    return shape.includes('A1') ? f.c >= needC && f.g >= needG : a.amd_micro_used < a.amd_micro_limit
  }
  const pickFree = () => {
    const next = accounts.filter((a) => hasRoom(a.id)).map((a) => a.id)
    setIds(next)
    toast(next.length ? `已选中 ${next.length} 个剩余额度足够 ${needC}C/${needG}G 的账号` : '没有额度足够的账号（需要先在概览页巡检一次）', { isErr: !next.length })
  }

  // Opened without a choice: the accounts with room for this machine.
  const [touched, setTouched] = useState(false)
  useEffect(() => {
    if (!open || touched || initialIds?.length || scope !== 'ALL' || !fleet) return
    setIds(accounts.filter((a) => hasRoom(a.id)).map((a) => a.id))
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, touched, fleet, needC, needG, shape])

  const submit = async () => {
    if (!ids.length) return toast('请至少选择一个账号', { isErr: true })
    if (resize && tOcpus === ocpus && tMem === mem) return toast('先抢的规格和目标规格一样，直接用「直接抢」即可', { isErr: true })
    setBusy(true)
    try {
      const keysBefore = new Set((await api.listSshKeys()).map((k) => k.id))
      const agentReq = { install_agent: autoAgent && !LOCAL_ORIGIN, server_url: PANEL_URL }
      const base = {
        display_name: name,
        shape,
        ocpus,
        memory_in_gbs: mem,
        boot_volume_gb: disk,
        interval_sec: interval,
        os_filter: os,
        ...choicePayload(ssh),
        jitter_sec: jitter,
        region: region || undefined,
        availability_domains: ads,
        fallback,
        post_open_ports: postOpenPorts,
        post_enable_ipv6: postEnableIpv6,
        mode,
        ...(resize ? { target_ocpus: tOcpus, target_memory_in_gbs: tMem, resize_step: step } : {}),
        depends_on_job_id: ids.length === 1 && dependsOn ? dependsOn : undefined,
        ...agentReq,
      }
      const { started, failed } = await api.fleetBatchGrab({ ...base, account_ids: ids, cloud_init_script: cloudInit.trim() || undefined })

      let queued = 0
      let queueFailed = 0
      for (const job of queueAmd > 0 ? started : []) {
        let prev = job.id
        const key = job.request?.ssh_key_id ? { ssh_key_id: job.request.ssh_key_id } : choicePayload(ssh)
        for (let k = 1; k <= queueAmd; k++) {
          try {
            const next = await api.startGrabJob({
              account_id: job.account_id,
              display_name: `oci-amd-micro-${k}`,
              shape: 'VM.Standard.E2.1.Micro',
              ocpus: 1,
              memory_in_gbs: 1,
              boot_volume_gb: 50,
              interval_sec: interval,
              jitter_sec: jitter,
              os_filter: os,
              ...key,
              cloud_init_script: cloudInit.trim() || undefined,
              region: region || undefined,
              post_open_ports: postOpenPorts,
              post_enable_ipv6: postEnableIpv6,
              depends_on_job_id: prev,
              ...agentReq,
            })
            prev = next.id
            queued++
          } catch {
            queueFailed += queueAmd - k + 1
            break
          }
        }
      }

      // Pairs the panel generated for these jobs: hand the private keys over right away.
      const fresh = [...new Set(started.map((j) => j.request?.ssh_key_id).filter((id): id is string => !!id && !keysBefore.has(id)))]
      const files: string[] = []
      for (const id of fresh) {
        const f = await exportKey(id)
        if (f) files.push(f)
      }

      const parts = [`已创建 ${started.length} 个任务`]
      if (queued) parts.push(`${queued} 个 AMD 任务排队中`)
      if (files.length) parts.push(`新密钥已下载：${files.join('、')}`)
      if (failed.length) parts.push(`${failed.length} 个失败：${failed.map((f) => `${f.account}（${f.error}）`).join('；')}`)
      if (queueFailed) parts.push(`${queueFailed} 个 AMD 排队任务创建失败`)
      toast(parts.join('，'), { isErr: started.length === 0 || failed.length > 0 })
      if (started.length) {
        onCreated?.()
        onClose()
      }
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  const sameAccountJobs = ids.length === 1 ? activeJobs.filter((j) => j.account_id === ids[0]) : []

  return (
    <Drawer
      open={open}
      onClose={onClose}
      width={620}
      title="创建抢机任务"
      footer={
        <>
          <span className="mr-auto text-[12px] text-ink-3">
            将创建 {ids.length} 个任务 · {ocpus}C / {mem}G{resize ? ` → ${tOcpus}C / ${tMem}G` : ''} / {disk}GB
          </span>
          <button className="btn" onClick={onClose}>
            取消
          </button>
          <button className="btn btn-primary" onClick={submit} disabled={busy || !ids.length || choiceIncomplete(ssh)}>
            <Rocket /> {busy ? '创建中…' : '开始抢机'}
          </button>
        </>
      }
    >
      <div className="space-y-6">
        <section>
          <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
            <h3 className="text-[13px] font-semibold">1. 规格</h3>
            <div className="seg" role="group" aria-label="抢机方式">
              <button type="button" aria-pressed={!resize} onClick={() => switchMode('launch')}>
                直接抢
              </button>
              <button type="button" aria-pressed={resize} onClick={() => switchMode('resize')}>
                升降配抢机
              </button>
            </div>
          </div>
          {resize && (
            <p className="mb-3 text-[12px] text-ink-3">先抢小规格，抢到后持续升配到目标；每次升配实例会重启一次。</p>
          )}
          {resize && <span className="field-label">先抢的小规格</span>}
          <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
            {PRESETS.filter((p) => !resize || p.shape.includes('Flex')).map((p) => (
              <button
                key={p.id}
                type="button"
                onClick={() => {
                  setShape(p.shape)
                  setOcpus(p.ocpus)
                  setMem(p.mem)
                }}
                className={`rounded-lg border px-3 py-2.5 text-left transition-colors ${
                  preset === p.id ? 'border-accent bg-accent-soft' : 'border-line hover:border-line-strong'
                }`}
              >
                <span className="block text-[13px] font-semibold">{p.label}</span>
                <span className="mono block text-[11px] text-ink-3">{p.shape.replace('VM.Standard.', '')}</span>
              </button>
            ))}
          </div>
          <div className="mt-3 grid grid-cols-3 gap-3">
            <Field label="OCPU">
              <input type="number" min={1} max={shape.includes('A1') ? 4 : 1} value={ocpus} onChange={(e) => setOcpus(Number(e.target.value))} className="input" />
            </Field>
            <Field label="内存 (GB)">
              <input type="number" min={1} max={shape.includes('A1') ? 24 : 1} value={mem} onChange={(e) => setMem(Number(e.target.value))} className="input" />
            </Field>
            <Field label="引导卷 (GB)">
              <input type="number" min={50} max={200} value={disk} onChange={(e) => setDisk(Number(e.target.value))} className="input" />
            </Field>
          </div>
          {overFree.length > 0 && (
            <p className="mt-2 rounded-md bg-warn-soft px-3 py-2 text-[12px] text-warn">
              {needC}C/{needG}G 超出免费剩余额度：
              {overFree
                .map((a) => {
                  const f = armFree(a.id)!
                  return `${a.tenancy_name || a.name}（余 ${f.c}C/${f.g}G${a.account_type === 'FREE' ? '，会一直抢不到' : a.account_type === 'PAYG' ? '，超出会计费' : ''}）`
                })
                .join('、')}
            </p>
          )}
          {resize && (
            <div className="mt-3 rounded-lg border border-line px-3.5 py-3">
              <span className="field-label">升配目标</span>
              <div className="grid grid-cols-3 items-end gap-3">
                <Field label="目标 OCPU">
                  <input
                    type="number"
                    min={1}
                    max={shape.includes('A1') ? 4 : 64}
                    value={tOcpus}
                    onChange={(e) => {
                      const v = Number(e.target.value)
                      setTOcpus(v)
                      if (shape.includes('A1')) setTMem(v * 6)
                    }}
                    className="input"
                  />
                </Field>
                <Field label="目标内存 (GB)">
                  <input type="number" min={1} max={shape.includes('A1') ? 24 : 1024} value={tMem} onChange={(e) => setTMem(Number(e.target.value))} className="input" />
                </Field>
                <label className="flex h-8 cursor-pointer items-center gap-1.5 text-[13px]" title="每次只多加 1 个 OCPU，每升成一级就保留下来；容量紧张时比一步到位更容易成功">
                  <input type="checkbox" checked={step} onChange={(e) => setStep(e.target.checked)} />
                  逐级升配
                </label>
              </div>
            </div>
          )}
          {fallbackOptions.length > 0 && (
            <div className="mt-3">
              <span className="field-label">没货时依次降级到</span>
              <div className="flex flex-wrap gap-2">
                {fallbackOptions.map((f) => (
                  <label key={f.ocpus} className={`flex cursor-pointer items-center gap-1.5 rounded-md border px-2.5 py-1.5 text-[12px] ${hasFb(f) ? 'border-accent bg-accent-soft' : 'border-line'}`}>
                    <input
                      type="checkbox"
                      checked={hasFb(f)}
                      onChange={() => setFallback(hasFb(f) ? fallback.filter((x) => x.ocpus !== f.ocpus) : [...fallback, f].sort((a, b) => b.ocpus - a.ocpus))}
                    />
                    {f.ocpus}C / {f.memory_in_gbs}G
                  </label>
                ))}
              </div>
            </div>
          )}
        </section>

        <section>
          <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
            <h3 className="text-[13px] font-semibold">
              2. 目标账号 <span className="font-normal text-ink-3">（已选 {ids.length} / {accounts.length}）</span>
            </h3>
            <div className="flex items-center gap-1">
              <button type="button" className="btn btn-ghost btn-sm" onClick={pickFree} title="根据最近一次巡检的额度数据自动勾选">
                <Sparkles /> 选额度足够的
              </button>
              <button type="button" className="btn btn-ghost btn-sm" onClick={() => (setTouched(true), setIds(accounts.map((a) => a.id)))}>
                全选
              </button>
              <button type="button" className="btn btn-ghost btn-sm" onClick={() => (setTouched(true), setIds([]))}>
                清空
              </button>
            </div>
          </div>
          {accounts.length > 6 && (
            <div className="mb-2">
              <SearchInput value={q} onChange={setQ} placeholder="筛选账号…" width={240} />
            </div>
          )}
          <div className="max-h-[260px] overflow-y-auto rounded-lg border border-line">
            {list.map((a) => {
              const on = ids.includes(a.id)
              const f = armFree(a.id)
              const st = health[a.id]?.status
              return (
                <label key={a.id} className={`flex cursor-pointer items-center gap-3 border-b border-line px-3 py-2 last:border-b-0 ${on ? 'bg-accent-soft' : 'hover:bg-surface-2'}`}>
                  <input type="checkbox" checked={on} onChange={() => (setTouched(true), setIds(on ? ids.filter((x) => x !== a.id) : [...ids, a.id]))} />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate font-medium">{a.tenancy_name || a.name}</span>
                    <span className="block truncate text-[12px] text-ink-3">
                      {a.region}
                      {a.user_email ? ` · ${a.user_email}` : ''}
                    </span>
                  </span>
                  {st && st !== 'ALIVE' && <span className="badge badge-bad">{st}</span>}
                  {f && (
                    <span className="mono flex flex-none items-center gap-1 text-[12px] text-ink-3" title="ARM 剩余额度">
                      {f.c >= needC && f.g >= needG && <CheckCircle2 className="h-3.5 w-3.5 text-good" aria-label="额度够用" />}
                      余 {f.c}C/{f.g}G
                    </span>
                  )}
                </label>
              )
            })}
            {list.length === 0 && <p className="py-6 text-center text-ink-3">没有匹配的账号</p>}
          </div>
        </section>

        <section>
          <p className="text-[12px] text-ink-3">
            其余都已设好：{os}、使用默认密钥{postOpenPorts ? '、放通端口' : ''}
            {autoAgent && !LOCAL_ORIGIN ? '、自动装 Agent' : ''}。抢到并能登录后通知你。
          </p>
          <button type="button" className="mt-2 inline-flex items-center gap-1 text-[13px] font-medium text-ink-2 hover:text-ink" onClick={() => setAdvanced((v) => !v)}>
            {advanced ? <ChevronDown className="h-4 w-4" /> : <ChevronRight className="h-4 w-4" />}
            更多选项
          </button>
          {advanced && (
            <div className="mt-3 grid grid-cols-2 gap-3">
              <Field label="实例名称">
                <input
                  value={name}
                  onChange={(e) => {
                    setName(e.target.value)
                    setNameTouched(true)
                  }}
                  className="input"
                />
              </Field>
              <Field label="系统镜像">
                <Select value={os} onChange={(e) => setOs(e.target.value)} className="select">
                  {osList.map((o) => (
                    <option key={o}>{o}</option>
                  ))}
                </Select>
              </Field>
              <Field label="SSH 密钥" className="col-span-2">
                <SshKeySelect value={ssh} onChange={setSsh} keys={sshKeys.data ?? []} accountKeys={accounts.filter((a) => ids.includes(a.id)).map((a) => a.default_ssh_pub_key)} />
              </Field>
              <div className="col-span-2">
                <span className="field-label">抢到后</span>
                <div className="flex flex-wrap gap-x-5 gap-y-2 text-[13px]">
                  <label className="flex cursor-pointer items-center gap-1.5">
                    <input type="checkbox" checked={postOpenPorts} onChange={(e) => setPostOpenPorts(e.target.checked)} />
                    放通全部端口
                  </label>
                  <label className="flex cursor-pointer items-center gap-1.5">
                    <input type="checkbox" checked={postEnableIpv6} onChange={(e) => setPostEnableIpv6(e.target.checked)} />
                    开启 IPv6
                  </label>
                  <AgentCheckbox checked={autoAgent} onChange={setAutoAgent} />
                </div>
              </div>
              <Field label="重试间隔（秒）" hint="太短容易被限流，建议 30–60">
                <input type="number" min={10} value={interval} onChange={(e) => setIntervalSec(Number(e.target.value))} className="input" />
              </Field>
              <Field label="随机抖动（秒）">
                <input type="number" min={0} max={300} value={jitter} onChange={(e) => setJitter(Number(e.target.value))} className="input" />
              </Field>
              <Field label="区域">
                <Select value={region} onChange={(e) => setRegion(e.target.value)} className="select">
                  <option value="">各账号的默认区域</option>
                  {regionOptions.map((r) => (
                    <option key={r}>{r}</option>
                  ))}
                </Select>
              </Field>
              <Field label="可用域" hint="不选则轮询全部">
                <div className="flex h-8 items-center gap-3">
                  {['AD-1', 'AD-2', 'AD-3'].map((ad) => (
                    <label key={ad} className="flex items-center gap-1 text-[13px]">
                      <input type="checkbox" checked={ads.includes(ad)} onChange={() => setAds(ads.includes(ad) ? ads.filter((x) => x !== ad) : [...ads, ad])} />
                      {ad}
                    </label>
                  ))}
                </div>
              </Field>
              {sameAccountJobs.length > 0 && (
                <Field label="开始时间" className="col-span-2">
                  <Select className="select" value={dependsOn} onChange={(e) => setDependsOn(e.target.value)}>
                    <option value="">立即开始</option>
                    {sameAccountJobs.map((j) => (
                      <option key={j.id} value={j.id}>
                        等「{j.display_name}」成功后
                      </option>
                    ))}
                  </Select>
                </Field>
              )}
              <Field label="成功后接着抢 AMD Micro" className="col-span-2">
                <div className="seg w-fit" role="group">
                  {([0, 1, 2] as const).map((n) => (
                    <button key={n} type="button" aria-pressed={queueAmd === n} onClick={() => setQueueAmd(n)}>
                      {n === 0 ? '不需要' : `${n} 台`}
                    </button>
                  ))}
                </div>
              </Field>
              <Field label="Cloud-init 开机脚本" className="col-span-2">
                <textarea rows={4} value={cloudInit} onChange={(e) => setCloudInit(e.target.value)} placeholder={'#!/bin/bash\n…'} className="textarea mono" />
              </Field>
            </div>
          )}
        </section>
      </div>
    </Drawer>
  )
}
