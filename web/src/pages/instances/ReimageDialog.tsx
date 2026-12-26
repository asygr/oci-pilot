import { useEffect, useState } from 'react'
import { AlertTriangle } from 'lucide-react'
import { FleetInstance, ImageInfo } from '../../api'
import { api2 } from '../../api2'
import { shortAd } from '../../lib/format'
import { asArray, errMsg } from '../../lib/hooks'
import { LOCAL_ORIGIN, PANEL_URL } from '../../lib/panel'
import { navigate } from '../../lib/router'
import { AgentCheckbox } from '../../ui/AgentCheckbox'
import { Field } from '../../ui/bits'
import { Dialog } from '../../ui/overlay'
import { Select } from '../../ui/Select'
import { findKey, useSshKeys } from '../../ui/SshKeySelect'
import { useToast } from '../../ui/toast'
import { useAccountInstances } from '../network/ReservedIpsPage'

/** A disk to put into a machine: an unattached boot volume or a boot volume backup. */
export interface DiskSource {
  kind: 'backup' | 'volume'
  id: string
  name: string
  account_id: string
  region: string
  /** volumes only fit machines in the same availability domain */
  ad?: string
}

/** Swap the system disk: a fresh image for `inst`, or `disk` into a machine chosen here. */
export function ReimageDialog({ inst, disk, onClose }: { inst?: FleetInstance | null; disk?: DiskSource | null; onClose: () => void }) {
  const toast = useToast()
  const open = Boolean(inst || disk)
  const [images, setImages] = useState<ImageInfo[] | null>(null)
  const [imageId, setImageId] = useState('')
  const [os, setOs] = useState('')
  const [size, setSize] = useState(50)
  const [target, setTarget] = useState('')
  const [drop, setDrop] = useState(false)
  const [agent, setAgent] = useState(!LOCAL_ORIGIN)
  const [busy, setBusy] = useState(false)
  const keys = useSshKeys(open)
  const peers = useAccountInstances(disk?.account_id ?? '', disk?.region ?? '')
  const fits = (peers ?? []).filter((i) => (i.lifecycle_state === 'RUNNING' || i.lifecycle_state === 'STOPPED') && (!disk?.ad || i.availability_domain === disk.ad))
  const machine = inst ?? fits.find((i) => i.id === target)

  useEffect(() => {
    setDrop(false)
    setTarget('')
    setAgent(!LOCAL_ORIGIN)
    if (!inst) return
    let live = true
    setImages(null)
    setOs('')
    setImageId('')
    setSize(50)
    api2
      .reimageOptions(inst.account_id, inst.id, inst.region)
      .then((r) => {
        if (!live) return
        const mine = asArray(r.custom).map((i) => ({ id: i.id, display_name: `我的镜像 · ${i.display_name}` }) as ImageInfo)
        const oracle = asArray(r.images)
        setOs(r.os ?? '')
        setImages([...mine, ...oracle])
        setImageId((oracle.find((i) => !i.display_name.includes('Minimal')) ?? oracle[0] ?? mine[0])?.id ?? '')
      })
      .catch((e) => live && (setImages([]), toast(errMsg(e), { isErr: true })))
    return () => {
      live = false
    }
  }, [inst, disk, toast])

  const key = inst ? findKey(asArray(keys.data), inst.ssh_authorized_keys) : undefined
  const locked = Boolean(inst && keys.data && !key?.has_private_key)
  const sourceId = disk?.id ?? imageId

  const submit = async () => {
    if (!machine || !sourceId) return
    setBusy(true)
    try {
      const acc = inst?.account_id ?? disk!.account_id
      const task = await api2.reimage(acc, machine.id, machine.region, {
        source: disk?.kind ?? 'image',
        source_id: sourceId,
        source_name: disk?.name ?? images?.find((i) => i.id === imageId)?.display_name ?? '',
        boot_volume_gb: disk ? undefined : size,
        drop_old: drop,
        install_agent: agent && !LOCAL_ORIGIN,
        server_url: PANEL_URL,
      })
      toast(disk ? '已开始换系统盘，进度在后台任务里' : '已开始重装，进度在后台任务里')
      onClose()
      navigate(`/compute/tasks?view=${encodeURIComponent(task.id)}`)
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog
      open={open}
      title={disk ? '换到一台机器上' : '重装系统'}
      description={disk?.name ?? inst?.display_name}
      width={520}
      onClose={onClose}
      footer={
        <>
          <button className="btn" onClick={onClose}>
            取消
          </button>
          <button className="btn btn-danger" onClick={submit} disabled={busy || !machine || !sourceId}>
            {busy ? '提交中…' : disk ? '关机并换上' : '重装系统'}
          </button>
        </>
      }
    >
      <div className="space-y-4">
        {disk ? (
          <Field label="换到哪台机器" hint={disk.ad ? `引导卷只能给同在 ${shortAd(disk.ad)} 的机器用` : '会在机器所在的可用域恢复成新系统盘'}>
            <Select value={target} onChange={(e) => setTarget(e.target.value)} disabled={!peers}>
              <option value="">{!peers ? '加载中…' : fits.length ? '选择机器…' : '没有可用的机器'}</option>
              {fits.map((i) => (
                <option key={i.id} value={i.id}>
                  {i.display_name} {i.public_ip ? `· ${i.public_ip}` : ''}
                </option>
              ))}
            </Select>
          </Field>
        ) : (
          <div className="grid gap-3 sm:grid-cols-[1fr_130px]">
            <Field label="镜像">
              <Select value={imageId} onChange={(e) => setImageId(e.target.value)} disabled={!images} searchable>
                {!images?.length && <option value="">{images ? '没有可用的镜像' : '加载中…'}</option>}
                {(images ?? []).map((i) => (
                  <option key={i.id} value={i.id}>
                    {i.display_name}
                  </option>
                ))}
              </Select>
            </Field>
            <Field label="系统盘 (GB)">
              <input type="number" min={50} max={200} value={size} onChange={(e) => setSize(Number(e.target.value))} className="input" />
            </Field>
          </div>
        )}
        <p className="rounded-md bg-surface-2 px-3 py-2 text-[13px] text-ink-2">
          {disk
            ? '新系统盘准备好之后才关机，中断约 3–5 分钟，公网 IP 不变。换盘出错会自动装回原来的系统盘。'
            : `会中断约 5–10 分钟，公网 IP 不变，出错时由 Oracle 恢复原来的系统盘。只能换成其他版本的 ${os || '同种系统'}，换成别的系统请用「DD 重装系统」。`}
        </p>
        {locked && (
          <p className="flex items-start gap-1.5 rounded-md bg-warn-soft px-3 py-2 text-[13px] text-warn">
            <AlertTriangle className="mt-0.5 h-3.5 w-3.5 flex-none" />
            <span>新系统只认创建这台机器时的密钥，而面板没有它的私钥。请确认你自己有，否则重装后登不上去；也可以改用「DD 重装系统」，能指定新密钥。</span>
          </p>
        )}
        <div className="space-y-2.5">
          <AgentCheckbox checked={agent} onChange={setAgent} label="完成后装好 Agent" />
          <label className="flex cursor-pointer items-start gap-1.5 text-[13px]">
            <input type="checkbox" className="mt-0.5" checked={drop} onChange={(e) => setDrop(e.target.checked)} />
            <span>
              确认新系统能登录后，删除原来的系统盘
              <span className="block text-[12px] text-ink-3">不勾选则保留，方便反悔；保留期间继续占用 200 GB 免费额度</span>
            </span>
          </label>
        </div>
      </div>
    </Dialog>
  )
}
