import { useEffect, useMemo, useState } from 'react'
import { ChevronDown, ChevronRight, Plus, Rocket } from 'lucide-react'
import { api, ImageInfo, ShapeInfo } from '../../api'
import { api2 } from '../../api2'
import { useApp, useFleet } from '../../app/store'
import { shortAd } from '../../lib/format'
import { errMsg } from '../../lib/hooks'
import { navigate } from '../../lib/router'
import { LOCAL_ORIGIN, PANEL_URL } from '../../lib/panel'
import { AgentCheckbox } from '../../ui/AgentCheckbox'
import { Field } from '../../ui/bits'
import { Drawer } from '../../ui/overlay'
import { useToast } from '../../ui/toast'
import { Select } from '../../ui/Select'
import { choiceIncomplete, choicePayload, NO_CHOICE, SshKeySelect, useKeyExport, useSshKeys } from '../../ui/SshKeySelect'

/** Shown until the account's own list is loaded, and when it cannot be read. */
const BASIC_SHAPES: ShapeInfo[] = [
  { shape: 'VM.Standard.A1.Flex', billing: 'LIMITED_FREE', processor: 'Ampere Altra', flex: true, max_ocpus: 2, max_memory_gb: 12, memory_per_ocpu: 6 },
  { shape: 'VM.Standard.E2.1.Micro', billing: 'ALWAYS_FREE', processor: 'AMD EPYC', flex: false, max_ocpus: 1, max_memory_gb: 1, memory_per_ocpu: 1 },
]
const MANY_SHAPES = 6

function useLoad<T>(fn: () => Promise<T>, deps: unknown[], enabled: boolean) {
  const [data, setData] = useState<T | null>(null)
  const [error, setError] = useState('')
  useEffect(() => {
    if (!enabled) return
    let live = true
    setData(null)
    setError('')
    fn()
      .then((d) => live && setData(d))
      .catch((e) => live && setError(errMsg(e)))
    return () => {
      live = false
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, enabled])
  return { data, error }
}

const CUSTOM = '__custom__'

export function CreateInstanceDrawer({ open, onClose, onCreated }: { open: boolean; onClose: () => void; onCreated: () => void }) {
  const app = useApp()
  const fleet = useFleet(open)
  const toast = useToast()
  const [acc, setAcc] = useState('')
  const [region, setRegion] = useState('')
  const [ad, setAd] = useState('')
  const [shape, setShape] = useState(BASIC_SHAPES[0].shape)
  const [allShapes, setAllShapes] = useState(false)
  const [ocpus, setOcpus] = useState(1)
  const [mem, setMem] = useState(6)
  const [os, setOs] = useState('')
  const [imageId, setImageId] = useState('')
  const [subnet, setSubnet] = useState('')
  const [disk, setDisk] = useState(50)
  const [vpus, setVpus] = useState(10)
  const [name, setName] = useState('')
  const [ssh, setSsh] = useState(NO_CHOICE)
  const sshKeys = useSshKeys(open)
  const exportKey = useKeyExport()
  const [cloudInit, setCloudInit] = useState('')
  const [publicIp, setPublicIp] = useState(true)
  const [agent, setAgent] = useState(!LOCAL_ORIGIN)
  const [advanced, setAdvanced] = useState(false)
  const [busy, setBusy] = useState(false)
  const [capacityErr, setCapacityErr] = useState('')

  const accountId = acc || ((app.scope !== 'ALL' && app.scopedIds[0]) || app.accounts[0]?.id || '')
  const account = app.accounts.find((a) => a.id === accountId)
  const regionOpts = account?.subscribed_regions?.length ? account.subscribed_regions : account ? [account.region] : []
  const reg = regionOpts.includes(region) ? region : regionOpts[0] ?? ''
  const shapeList = useLoad(() => api.listShapes(accountId, reg), [accountId, reg], open && Boolean(accountId && reg))
  const shapes = shapeList.data?.length ? shapeList.data : BASIC_SHAPES
  const spec = shapes.find((s) => s.shape === shape) ?? shapes[0]
  const audit = fleet?.accounts.find((a) => a.account.id === accountId)?.audit

  const ads = useLoad(() => api.listAds(accountId, reg), [accountId, reg], open && Boolean(accountId && reg))
  const oses = useLoad(() => api.listOs(accountId, shape, reg), [accountId, reg, shape], open && Boolean(accountId && reg))
  const customs = useLoad(() => api2.listImages(accountId, reg), [accountId, reg], open && Boolean(accountId && reg))
  const customAvail = (customs.data ?? []).filter((i) => i.lifecycle_state === 'AVAILABLE')
  const images = useLoad<ImageInfo[]>(
    () =>
      os === CUSTOM
        ? Promise.resolve(customAvail.map((i) => ({ id: i.id, display_name: `${i.display_name}（${i.operating_system} ${i.operating_system_version}）` }) as ImageInfo))
        : api.listImages(accountId, shape, reg, os),
    [accountId, reg, shape, os, customs.data],
    open && Boolean(accountId && reg && os),
  )
  const subnets = useLoad(() => api.listSubnets(accountId, reg), [accountId, reg], open && Boolean(accountId && reg))

  useEffect(() => {
    if (ads.data && !ads.data.includes(ad)) setAd(ads.data[0] ?? '')
  }, [ads.data, ad])
  useEffect(() => {
    if (oses.data && !oses.data.includes(os) && os !== CUSTOM) setOs(oses.data.find((o) => o === 'Canonical Ubuntu') ?? oses.data[0] ?? '')
  }, [oses.data, os])
  useEffect(() => {
    if (images.data) setImageId(images.data.find((i) => !i.display_name.includes('Minimal'))?.id ?? images.data[0]?.id ?? '')
  }, [images.data])
  useEffect(() => {
    if (subnets.data && !subnets.data.some((s) => s.id === subnet)) setSubnet(subnets.data.find((s) => !s.prohibit_public_ip)?.id ?? subnets.data[0]?.id ?? '')
  }, [subnets.data, subnet])
  useEffect(() => {
    if (spec.shape !== shape) setShape(spec.shape)
    if (!spec.flex) {
      setOcpus(spec.max_ocpus)
      setMem(spec.max_memory_gb)
    } else {
      const c = Math.min(ocpus, spec.max_ocpus)
      setOcpus(c)
      setMem(Math.min(c * spec.memory_per_ocpu, spec.max_memory_gb))
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [shape, spec.shape, spec.max_ocpus, spec.max_memory_gb])
  useEffect(() => {
    if (open) setCapacityErr('')
  }, [open])
  // Start from what is still free on this account: ARM first, then the AMD micro.
  const free = audit && { c: Math.floor(audit.arm_ocpus_limit - audit.arm_ocpus_used), g: Math.floor(audit.arm_memory_gb_limit - audit.arm_memory_gb_used), micro: audit.amd_micro_limit - audit.amd_micro_used }
  const freeKey = free ? `${accountId}/${free.c}/${free.g}/${free.micro}` : ''
  useEffect(() => {
    if (!open || !free) return
    if (free.c >= 1 && free.g >= 1) {
      setShape(BASIC_SHAPES[0].shape)
      setOcpus(free.c)
      setMem(Math.min(free.g, free.c * 6))
    } else if (free.micro >= 1) setShape(BASIC_SHAPES[1].shape)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, freeKey])

  const autoName = useMemo(() => `${shape.includes('A1') ? 'arm' : 'amd'}-${ocpus}c${mem}g-${new Date().toISOString().slice(5, 10).replace('-', '')}`, [shape, ocpus, mem])

  const common = () => ({
    display_name: name.trim() || autoName,
    shape,
    image_id: imageId,
    subnet_id: subnet || undefined,
    boot_volume_gb: disk,
    boot_volume_vpus_per_gb: vpus,
    ...choicePayload(ssh),
    cloud_init_script: cloudInit.trim() || undefined,
    assign_public_ip: publicIp,
    install_agent: agent && !LOCAL_ORIGIN,
    server_url: PANEL_URL,
  })

  const submit = async () => {
    if (!ad || !imageId) return toast('可用域或镜像还没加载好', { isErr: true })
    setBusy(true)
    setCapacityErr('')
    try {
      const r = await api.createInstance(accountId, reg, {
        ...common(),
        availability_domain: ad,
        ocpus: spec.flex ? ocpus : undefined,
        memory_in_gbs: spec.flex ? mem : undefined,
      })
      const file = r.ssh_key?.generated && r.ssh_key.id ? await exportKey(r.ssh_key.id) : null
      toast(`已提交创建「${r.displayName}」，后台会跟进到可以登录为止${file ? `。已生成新密钥并下载 ${file}` : ''}`, { actionLabel: '看进度', onAction: () => navigate('/compute/tasks?kind=ONBOARD') })
      onCreated()
      onClose()
    } catch (e) {
      const msg = errMsg(e)
      if (/capacity|资源不足/i.test(msg)) {
        setCapacityErr(msg)
        await toGrab()
      }
      else toast(msg, { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  // Out of stock: the same machine, retried in the background until it is there.
  const toGrab = async () => {
    setBusy(true)
    try {
      const job = await api.startGrabJob({ ...common(), account_id: accountId, region: reg, ocpus: spec.flex ? ocpus : 1, memory_in_gbs: spec.flex ? mem : 1, os_filter: os === CUSTOM ? undefined : os, interval_sec: 40, jitter_sec: 10 })
      const key = job.request?.ssh_key_id
      const file = ssh.mode === 'auto' && key ? await exportKey(key) : null
      toast(`现在没货，已转为后台抢机，抢到后自动接入并通知${file ? `。新密钥已下载 ${file}` : ''}`)
      onClose()
      navigate('/compute/grabber')
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  const noSubnet = subnets.data && subnets.data.length === 0
  return (
    <Drawer
      open={open}
      onClose={onClose}
      width={640}
      title="创建实例"
      description="默认按剩余的免费额度选好规格，直接点创建即可。没货时自动转为后台抢机，抢到后通知你。"
      footer={
        <>
          <span className="mr-auto text-[12px] text-ink-3">
            {reg} · {shortAd(ad || '—')} · {spec.flex ? `${ocpus}C/${mem}G` : '1C/1G'} · {disk}GB
          </span>
          <button className="btn" onClick={onClose}>
            取消
          </button>
          <button className="btn btn-primary" onClick={submit} disabled={busy || !imageId || !ad || choiceIncomplete(ssh)}>
            <Plus /> {busy ? '创建中…' : '创建'}
          </button>
        </>
      }
    >
      <div className="space-y-6">
        {capacityErr && (
          <div className="rounded-lg border border-warn/30 bg-warn-soft p-3 text-[13px]">
            <p className="text-warn">{capacityErr}</p>
            <button
              className="btn btn-sm btn-primary mt-2"
              disabled={busy}
              onClick={toGrab}
            >
              <Rocket /> 转为抢机任务
            </button>
          </div>
        )}

        <section>
          <h3 className="mb-2 text-[13px] font-semibold">1. 账号</h3>
          <div className="grid gap-3">
            <Field label="账号">
              <Select className="select" value={accountId} onChange={(e) => (setAcc(e.target.value), setRegion(''))}>
                {app.accounts.map((a) => (
                  <option key={a.id} value={a.id}>
                    {a.tenancy_name || a.name}
                  </option>
                ))}
              </Select>
            </Field>
          </div>
          {ads.error && <p className="mt-1 break-words text-[12px] text-bad">{ads.error}</p>}
        </section>

        <section>
          <h3 className="mb-2 text-[13px] font-semibold">2. 规格</h3>
          <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
            {(allShapes ? shapes : shapes.filter((s, i) => i < MANY_SHAPES || s.shape === shape)).map((s) => (
              <button
                key={s.shape}
                type="button"
                onClick={() => setShape(s.shape)}
                className={`flex items-center justify-between rounded-lg border px-3 py-2 text-left ${shape === s.shape ? 'border-accent bg-accent-soft' : 'border-line hover:border-line-strong'}`}
              >
                <span className="min-w-0">
                  <span className="block text-[13px] font-semibold">{s.shape.replace('VM.Standard', '').replace(/^\./, '')}</span>
                  <span className="block truncate text-[11px] text-ink-3" title={s.processor}>
                    {s.processor}
                  </span>
                </span>
                {s.billing === 'ALWAYS_FREE' ? <span className="badge badge-good">免费</span> : s.billing === 'LIMITED_FREE' ? <span className="badge badge-good">额度内免费</span> : <span className="badge">收费</span>}
              </button>
            ))}
          </div>
          {shapes.length > MANY_SHAPES && (
            <button type="button" className="link mt-2 text-[12px]" onClick={() => setAllShapes((v) => !v)}>
              {allShapes ? '收起' : `显示全部 ${shapes.length} 种规格`}
            </button>
          )}
          {shapeList.error && <p className="mt-1 break-words text-[12px] text-bad">规格列表读取失败，只显示两种免费规格：{shapeList.error}</p>}
          {spec.flex && (
            <div className="mt-3 grid grid-cols-2 gap-3">
              <Field label={`OCPU：${ocpus}`}>
                <input
                  type="range"
                  min={1}
                  max={spec.max_ocpus}
                  value={ocpus}
                  onChange={(e) => {
                    const c = Number(e.target.value)
                    setOcpus(c)
                    setMem(Math.min(c * spec.memory_per_ocpu, spec.max_memory_gb))
                  }}
                  className="w-full"
                />
              </Field>
              <Field label="内存 (GB)">
                <input type="number" className="input" min={1} max={spec.max_memory_gb} value={mem} onChange={(e) => setMem(Number(e.target.value))} />
              </Field>
            </div>
          )}
        </section>

        <section>
          <h3 className="mb-2 text-[13px] font-semibold">3. 镜像与磁盘</h3>
          <div className="grid gap-3 sm:grid-cols-2">
            <Field label="操作系统">
              <Select className="select" value={os} onChange={(e) => setOs(e.target.value)} disabled={!oses.data}>
                {(oses.data ?? []).map((o) => (
                  <option key={o}>{o}</option>
                ))}
                {customAvail.length > 0 && <option value={CUSTOM}>我的自定义镜像（{customAvail.length}）</option>}
              </Select>
            </Field>
            <Field label="引导卷 (GB)" hint={audit ? `免费额度还剩 ${Math.max(0, audit.boot_volume_gb_limit - audit.boot_volume_gb_used)} / ${audit.boot_volume_gb_limit} GB` : '免费额度由引导卷和块存储共用'}>
              <input type="number" className="input" min={47} max={32768} value={disk} onChange={(e) => setDisk(Number(e.target.value))} />
            </Field>
          </div>
          {oses.error && <p className="mt-1 break-words text-[12px] text-bad">{oses.error}</p>}
          <p className="mt-2 text-[12px] text-ink-3">需要 Debian、Windows 等其他系统时，可以先用 Ubuntu 创建，再到实例「重装系统」或自行 DD。</p>
        </section>

        <section>
          <p className="text-[12px] text-ink-3">
            其余都已设好：{agent && !LOCAL_ORIGIN ? '自动装 Agent、' : ''}
            {publicIp ? '分配公网 IP、' : ''}
            {noSubnet ? '自动建好网络（放通全部端口）、' : ''}使用默认密钥，能登录了会通知你。
          </p>
          <button type="button" className="mt-2 inline-flex items-center gap-1 text-[13px] font-medium text-ink-2 hover:text-ink" onClick={() => setAdvanced((v) => !v)}>
            {advanced ? <ChevronDown className="h-4 w-4" /> : <ChevronRight className="h-4 w-4" />}
            更多选项
          </button>
          {advanced && (
            <div className="mt-3 space-y-3">
              <div className="grid gap-3 sm:grid-cols-2">
                <Field label="区域">
                  <Select className="select" value={reg} onChange={(e) => setRegion(e.target.value)}>
                    {regionOpts.map((r) => (
                      <option key={r}>{r}</option>
                    ))}
                  </Select>
                </Field>
                <Field label="可用域">
                  <Select className="select" value={ad} onChange={(e) => setAd(e.target.value)} disabled={!ads.data}>
                    {(ads.data ?? []).map((a) => (
                      <option key={a} value={a}>
                        {shortAd(a)}
                      </option>
                    ))}
                  </Select>
                </Field>
                <Field label="镜像版本">
                  <Select className="select" value={imageId} onChange={(e) => setImageId(e.target.value)} disabled={!images.data}>
                    {(images.data ?? []).map((i) => (
                      <option key={i.id} value={i.id}>
                        {i.display_name}
                      </option>
                    ))}
                  </Select>
                </Field>
                <Field label="磁盘性能（VPU/GB）" hint="10 = 均衡，免费；更高需付费">
                  <Select className="select" value={vpus} onChange={(e) => setVpus(Number(e.target.value))}>
                    <option value={10}>10 · 均衡</option>
                    <option value={20}>20 · 高性能</option>
                    <option value={30}>30 · 超高性能</option>
                  </Select>
                </Field>
                <Field label="子网">
                  <Select className="select" value={subnet} onChange={(e) => setSubnet(e.target.value)} disabled={!subnets.data}>
                    {(subnets.data ?? []).map((s) => (
                      <option key={s.id} value={s.id}>
                        {s.display_name} · {s.cidr_block}
                        {s.prohibit_public_ip ? '（私有）' : ''}
                      </option>
                    ))}
                  </Select>
                </Field>
                <Field label="实例名称">
                  <input className="input" value={name} onChange={(e) => setName(e.target.value)} placeholder={autoName} />
                </Field>
                <Field label="SSH 密钥" className="sm:col-span-2">
                  <SshKeySelect value={ssh} onChange={setSsh} keys={sshKeys.data ?? []} accountKeys={[account?.default_ssh_pub_key]} />
                </Field>
              </div>
              <div className="mt-3 flex flex-wrap gap-x-5 gap-y-2">
                <label className="flex items-center gap-1.5 text-[13px]">
                  <input type="checkbox" checked={publicIp} onChange={(e) => setPublicIp(e.target.checked)} /> 分配公网 IPv4
                </label>
                <AgentCheckbox checked={agent} onChange={setAgent} />
              </div>
              <Field label="Cloud-init 脚本" hint="首次开机时执行，例如开启 root 密码登录、安装软件">
                <textarea rows={5} className="textarea mono" value={cloudInit} onChange={(e) => setCloudInit(e.target.value)} placeholder={'#!/bin/bash\n…'} />
              </Field>
            </div>
          )}
        </section>
      </div>
    </Drawer>
  )
}
