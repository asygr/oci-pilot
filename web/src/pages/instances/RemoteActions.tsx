import { useEffect, useState } from 'react'
import { Cpu, HardDriveDownload } from 'lucide-react'
import { api, FleetInstance, SshKeyInfo } from '../../api'
import { api2 } from '../../api2'
import { errMsg } from '../../lib/hooks'
import { href, navigate } from '../../lib/router'
import { MenuItem } from '../../ui/Menu'
import { Field } from '../../ui/bits'
import { Dialog } from '../../ui/overlay'
import { Select } from '../../ui/Select'
import { findKey } from '../../ui/SshKeySelect'
import { useToast } from '../../ui/toast'

export const LOCAL_ORIGIN = /^https?:\/\/(localhost|127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(window.location.origin)

const SYSTEMS = [
  { v: 'debian|12', label: 'Debian 12' },
  { v: 'debian|13', label: 'Debian 13' },
  { v: 'ubuntu|24.04', label: 'Ubuntu 24.04' },
  { v: 'ubuntu|22.04', label: 'Ubuntu 22.04' },
  { v: 'rocky|9', label: 'Rocky Linux 9' },
  { v: 'almalinux|9', label: 'AlmaLinux 9' },
  { v: 'oracle|9', label: 'Oracle Linux 9' },
  { v: 'alpine|', label: 'Alpine（无 systemd，不装 Agent）' },
]

type Mode = 'agent' | 'dd'

/** How the panel logs in to the machine as it is now. */
function LoginFields({
  keys,
  inst,
  hasAgent,
  keyId,
  setKeyId,
  pasted,
  setPasted,
}: {
  keys: SshKeyInfo[]
  inst: FleetInstance
  hasAgent: boolean
  keyId: string
  setKeyId: (v: string) => void
  pasted: string
  setPasted: (v: string) => void
}) {
  if (hasAgent) return <p className="rounded-md bg-surface-2 px-3 py-2 text-ink-2">这台机器的 Agent 在线，直接通过 Agent 执行。</p>
  const launched = findKey(keys, inst.ssh_authorized_keys)
  const usable = keys.filter((k) => k.has_private_key)
  return (
    <Field
      label="登录现在的系统"
      hint={
        keyId === 'paste'
          ? '只用于这一次，不会保存'
          : launched?.has_private_key && !keyId
            ? `用创建时的密钥「${launched.name}」，依次尝试 ubuntu / opc / root`
            : undefined
      }
    >
      <Select value={keyId} onChange={(e) => setKeyId(e.target.value)}>
        <option value="">{launched?.has_private_key ? `创建时的密钥（${launched.name}）` : '自动匹配密钥库'}</option>
        {usable.map((k) => (
          <option key={k.id} value={k.id}>
            {k.name}
          </option>
        ))}
        <option value="paste">粘贴私钥…</option>
      </Select>
      {keyId === 'paste' && (
        <textarea
          className="input mono mt-2 h-28 text-[12px]"
          placeholder="-----BEGIN OPENSSH PRIVATE KEY-----"
          value={pasted}
          onChange={(e) => setPasted(e.target.value)}
        />
      )}
    </Field>
  )
}

/** "Install agent" and "DD reinstall" for instances that already exist. */
export function useRemoteActions() {
  const toast = useToast()
  const [mode, setMode] = useState<Mode | null>(null)
  const [inst, setInst] = useState<FleetInstance | null>(null)
  const [keys, setKeys] = useState<SshKeyInfo[]>([])
  const [hasAgent, setHasAgent] = useState(false)
  const [keyId, setKeyId] = useState('')
  const [pasted, setPasted] = useState('')
  const [system, setSystem] = useState('debian|12')
  const [newKey, setNewKey] = useState('')
  const [port, setPort] = useState(22)
  const [withAgent, setWithAgent] = useState(!LOCAL_ORIGIN)
  const [confirm, setConfirm] = useState('')
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (!inst) return
    api.listSshKeys().then(setKeys, () => setKeys([]))
    api.listAgents().then(
      (a) => setHasAgent(a.some((x) => x.online && x.metrics?.public_ip && x.metrics.public_ip === inst.public_ip)),
      () => setHasAgent(false),
    )
  }, [inst])

  const open = (m: Mode, i: FleetInstance) => {
    setMode(m)
    setInst(i)
    setKeyId('')
    setPasted('')
    setConfirm('')
    setHasAgent(false)
    setWithAgent(!LOCAL_ORIGIN)
  }
  const close = () => (setMode(null), setInst(null))

  const items = (i: FleetInstance, b: boolean): MenuItem[] => {
    const off = b || i.lifecycle_state !== 'RUNNING' || !i.public_ip
    return [
      {
        label: '安装 Agent',
        icon: Cpu,
        disabled: off,
        hint: '经 SSH 自动安装',
        onSelect: () => open('agent', i),
      },
      {
        label: 'DD 重装系统',
        icon: HardDriveDownload,
        disabled: off,
        hint: '换 Debian / Ubuntu 等',
        onSelect: () => open('dd', i),
      },
    ]
  }

  const login = () => (keyId === 'paste' ? { private_key: pasted } : keyId ? { key_id: keyId } : {})
  const server_url = window.location.origin + window.location.pathname.replace(/\/$/, '')
  const [os, version] = system.split('|')
  const systemd = os !== 'alpine'

  const submit = async () => {
    if (!inst || !mode) return
    setBusy(true)
    try {
      const task =
        mode === 'agent'
          ? await api2.installAgentOn(inst.account_id, inst.id, inst.region, {
              server_url,
              ...login(),
            })
          : await api2.reinstallOs(inst.account_id, inst.id, inst.region, {
              server_url,
              os,
              version,
              new_key_id: newKey || undefined,
              ssh_port: port,
              install_agent: withAgent && systemd,
              confirm,
              login: login(),
            })
      toast(mode === 'agent' ? '已开始安装 Agent，进度在后台任务里' : '已开始重装，通常 10–30 分钟，进度在后台任务里')
      close()
      navigate(`/compute/tasks?view=${encodeURIComponent(task.id)}`)
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  const needLogin = !hasAgent && keyId === 'paste' && !pasted.trim()
  const ready = inst && !busy && !needLogin && (mode === 'agent' ? !LOCAL_ORIGIN : confirm.trim() === inst.display_name)
  const usable = keys.filter((k) => k.has_private_key)
  const defaultKey = usable.find((k) => k.is_default)

  const dialogs = (
    <Dialog
      open={Boolean(inst && mode)}
      title={mode === 'agent' ? `安装 Agent · ${inst?.display_name ?? ''}` : `DD 重装系统 · ${inst?.display_name ?? ''}`}
      width={540}
      tone={mode === 'dd' ? 'danger' : undefined}
      onClose={close}
      footer={
        <>
          <button className="btn" onClick={close}>
            取消
          </button>
          <button className={mode === 'dd' ? 'btn btn-danger' : 'btn btn-primary'} disabled={!ready} onClick={submit}>
            {busy ? '提交中…' : mode === 'dd' ? '清空磁盘并重装' : '安装'}
          </button>
        </>
      }
    >
      {inst && mode === 'agent' && (
        <div className="space-y-4">
          {LOCAL_ORIGIN && <p className="rounded-md bg-warn-soft px-3 py-2 text-warn">当前用内网地址打开面板，服务器连不回来。请用公网地址打开面板再安装。</p>}
          <LoginFields keys={keys} inst={inst} hasAgent={hasAgent} keyId={keyId} setKeyId={setKeyId} pasted={pasted} setPasted={setPasted} />
          <p className="text-[12px] text-ink-3">装好后在「节点控制」里查看；这台机器之后的 OCI API 请求也会经它发出。</p>
        </div>
      )}
      {inst && mode === 'dd' && (
        <div className="space-y-4">
          <p className="rounded-md bg-bad-soft px-3 py-2 text-bad">会清空整块系统盘，数据无法找回。公网 IP 不变。</p>
          <div className="grid grid-cols-2 gap-3">
            <Field label="新系统">
              <Select value={system} onChange={(e) => setSystem(e.target.value)}>
                {SYSTEMS.map((s) => (
                  <option key={s.v} value={s.v}>
                    {s.label}
                  </option>
                ))}
              </Select>
            </Field>
            <Field label="SSH 端口">
              <input className="input" type="number" min={1} max={65535} value={port} onChange={(e) => setPort(Number(e.target.value) || 22)} />
            </Field>
          </div>
          <Field label="新系统的 root 密钥" hint={newKey || defaultKey ? '密码登录会关闭，只能用这个密钥登录' : '会生成一对新密钥存进密钥库，可随时导出私钥'}>
            <Select value={newKey} onChange={(e) => setNewKey(e.target.value)}>
              <option value="">{defaultKey ? `面板默认（${defaultKey.name}）` : '生成新密钥'}</option>
              {usable
                .filter((k) => k.id !== defaultKey?.id)
                .map((k) => (
                  <option key={k.id} value={k.id}>
                    {k.name}
                  </option>
                ))}
            </Select>
          </Field>
          <LoginFields keys={keys} inst={inst} hasAgent={hasAgent} keyId={keyId} setKeyId={setKeyId} pasted={pasted} setPasted={setPasted} />
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={withAgent && systemd} disabled={LOCAL_ORIGIN || !systemd} onChange={(e) => setWithAgent(e.target.checked)} />
            装好后自动安装 Agent
            {LOCAL_ORIGIN && <span className="text-[12px] text-ink-3">（需用公网地址打开面板）</span>}
          </label>
          {port !== 22 && (
            <p className="text-[12px] text-ink-3">
              改了端口记得在{' '}
              <a className="link" href={href('/network/security-lists')}>
                安全列表
              </a>{' '}
              放通 {port}。
            </p>
          )}
          <Field label={`输入实例名称「${inst.display_name}」确认`}>
            <input className="input" value={confirm} onChange={(e) => setConfirm(e.target.value)} />
          </Field>
          <p className="text-[12px] text-ink-3">
            使用开源脚本{' '}
            <a className="link" href="https://github.com/bin456789/reinstall" target="_blank" rel="noreferrer">
              bin456789/reinstall
            </a>
            。安装中可用串口控制台查看进度。
          </p>
        </div>
      )}
    </Dialog>
  )

  return { items, dialogs }
}
