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
// Same file the backend validates against (src/reinstall.rs).
import catalog from '../../../../src/reinstall_systems.json'

export const LOCAL_ORIGIN = /^https?:\/\/(localhost|127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(window.location.origin)

type Distro = { key: string; name: string; versions: string[]; default: string; agent: boolean }
const LINUX: Distro[] = catalog.linux
const WIN_IMAGES: { name: string; arm64: boolean }[] = catalog.windows.images
const WIN_LANGS: { key: string; name: string }[] = catalog.windows.langs
const isArm = (shape: string) => /\.A\d/.test(shape)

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
  saveKey,
  setSaveKey,
}: {
  keys: SshKeyInfo[]
  inst: FleetInstance
  hasAgent: boolean
  keyId: string
  setKeyId: (v: string) => void
  pasted: string
  setPasted: (v: string) => void
  saveKey: boolean
  setSaveKey: (v: boolean) => void
}) {
  if (hasAgent)
    return (
      <Field label="执行方式">
        <p className="rounded-md bg-surface-2 px-3 py-2 text-ink-2">这台机器的 Agent 在线，直接通过 Agent 执行，不需要私钥。</p>
      </Field>
    )
  const launched = findKey(keys, inst.ssh_authorized_keys)
  const usable = keys.filter((k) => k.has_private_key)
  // Machines launched outside the panel (or before the key library) have no private key here.
  const nothing = !launched?.has_private_key && usable.length === 0
  return (
    <Field
      label="登录现在的系统"
      hint={
        keyId === 'paste'
          ? undefined
          : launched?.has_private_key && !keyId
            ? `用创建时的密钥「${launched.name}」，依次尝试 ubuntu / opc / root`
            : undefined
      }
    >
      {nothing && (
        <p className="mb-2 rounded-md bg-surface-2 px-3 py-2 text-[12px] text-ink-2">
          {launched
            ? `这台机器创建时用的是「${launched.name}」，但库里只有它的公钥，没有私钥。`
            : '密钥库里没有这台机器的私钥（它是用你自己的密钥创建的）。'}
          把你平时登录这台机器用的私钥粘贴到下面即可。
        </p>
      )}
      <Select value={keyId} onChange={(e) => setKeyId(e.target.value)}>
        {!nothing && <option value="">{launched?.has_private_key ? `创建时的密钥（${launched.name}）` : '自动匹配密钥库'}</option>}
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
      {keyId === 'paste' && (
        <label className="mt-2 flex items-start gap-2 text-[12px] text-ink-2">
          <input type="checkbox" className="mt-0.5" checked={saveKey} onChange={(e) => setSaveKey(e.target.checked)} />
          <span>存进密钥库。用同一把密钥创建的其他机器，以后不用再粘贴，会自动匹配。</span>
        </label>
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
  const [saveKey, setSaveKey] = useState(true)
  const [os, setOs] = useState('debian')
  const [version, setVersion] = useState('12')
  const [winImage, setWinImage] = useState(WIN_IMAGES[0].name)
  const [winLang, setWinLang] = useState('zh-cn')
  const [winPass, setWinPass] = useState('')
  const [img, setImg] = useState('')
  const [newKey, setNewKey] = useState('')
  const [port, setPort] = useState<number | ''>('')
  const [withAgent, setWithAgent] = useState(!LOCAL_ORIGIN)
  const [confirm, setConfirm] = useState('')
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (!inst) return
    api.listSshKeys().then(
      (ks) => {
        setKeys(ks)
        // No private key the panel could use: go straight to pasting one.
        if (!findKey(ks, inst.ssh_authorized_keys)?.has_private_key && !ks.some((k) => k.has_private_key)) setKeyId('paste')
      },
      () => setKeys([]),
    )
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
    setSaveKey(true)
    setConfirm('')
    setWinPass('')
    setPort('')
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

  const login = () => (keyId === 'paste' ? { private_key: pasted, save_key: saveKey } : keyId ? { key_id: keyId } : {})
  const server_url = window.location.origin + window.location.pathname.replace(/\/$/, '')
  const distro = LINUX.find((d) => d.key === os)
  const windows = os === 'windows'
  const agentOk = Boolean(distro?.agent)
  const defaultPort = windows ? 3389 : 22
  const realPort = port || defaultPort
  const arm = inst ? isArm(inst.shape) : false
  const pickOs = (v: string) => {
    setOs(v)
    const d = LINUX.find((x) => x.key === v)
    setVersion(d ? d.default : '')
    if (v === 'windows' && arm) setWinImage(WIN_IMAGES.find((w) => w.arm64)?.name ?? WIN_IMAGES[0].name)
  }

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
              image_name: windows ? winImage : undefined,
              lang: windows ? winLang : undefined,
              password: windows ? winPass : undefined,
              img: os === 'dd' ? img.trim() : undefined,
              new_key_id: windows ? undefined : newKey || undefined,
              ssh_port: realPort,
              install_agent: withAgent && agentOk,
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
  const ddIncomplete = (windows && winPass.length < 8) || (os === 'dd' && !/^https?:\/\/\S+$/.test(img.trim()))
  const ready = inst && !busy && !needLogin && (mode === 'agent' ? !LOCAL_ORIGIN : !ddIncomplete && confirm.trim() === inst.display_name)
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
          <LoginFields keys={keys} inst={inst} hasAgent={hasAgent} keyId={keyId} setKeyId={setKeyId} pasted={pasted} setPasted={setPasted} saveKey={saveKey} setSaveKey={setSaveKey} />
          <p className="text-[12px] text-ink-3">装好后在「节点控制」里查看；这台机器之后的 OCI API 请求也会经它发出。</p>
        </div>
      )}
      {inst && mode === 'dd' && (
        <div className="space-y-4">
          <p className="rounded-md bg-bad-soft px-3 py-2 text-bad">会清空整块系统盘，数据无法找回。公网 IP 不变。</p>
          <div className="grid grid-cols-[1fr_1fr_110px] gap-3">
            <Field label="新系统">
              <Select value={os} onChange={(e) => pickOs(e.target.value)} searchable>
                {LINUX.map((d) => (
                  <option key={d.key} value={d.key}>
                    {d.name}
                  </option>
                ))}
                <option value="windows">Windows</option>
                <option value="dd">自定义镜像（DD）</option>
              </Select>
            </Field>
            {distro && (
              <Field label="版本">
                {distro.versions.length ? (
                  <Select value={version} onChange={(e) => setVersion(e.target.value)}>
                    {distro.versions.map((v) => (
                      <option key={v} value={v}>
                        {v}
                      </option>
                    ))}
                  </Select>
                ) : (
                  <input className="input" disabled value="滚动更新" />
                )}
              </Field>
            )}
            {windows && (
              <Field label="语言">
                <Select value={winLang} onChange={(e) => setWinLang(e.target.value)}>
                  {WIN_LANGS.map((l) => (
                    <option key={l.key} value={l.key}>
                      {l.name}
                    </option>
                  ))}
                </Select>
              </Field>
            )}
            {os === 'dd' && <div />}
            <Field label={windows ? '远程桌面端口' : 'SSH 端口'}>
              <input
                className="input"
                type="number"
                min={1}
                max={65535}
                placeholder={String(defaultPort)}
                value={port}
                onChange={(e) => setPort(e.target.value ? Math.min(65535, Math.max(1, Number(e.target.value))) : '')}
              />
            </Field>
          </div>
          {windows && (
            <>
              <Field label="Windows 版本" hint={arm ? 'ARM 机器只能装 Windows 10/11；Windows 在甲骨文 ARM 上不保证能启动' : '至少 2 GB 内存、20 GB 硬盘'}>
                <Select value={winImage} onChange={(e) => setWinImage(e.target.value)}>
                  {WIN_IMAGES.map((w) => (
                    <option key={w.name} value={w.name} disabled={arm && !w.arm64}>
                      {arm && !w.arm64 ? `${w.name}（无 ARM 版）` : w.name}
                    </option>
                  ))}
                </Select>
              </Field>
              <Field label="Administrator 密码" hint="至少 8 位，字母、数字和符号；面板不保存这个密码，请自己记好">
                <input
                  className="input mono"
                  type="text"
                  autoComplete="off"
                  value={winPass}
                  onChange={(e) => setWinPass(e.target.value.replace(/[\s'\\]/g, ''))}
                />
              </Field>
            </>
          )}
          {os === 'dd' && (
            <Field label="镜像地址" hint="raw / vhd 镜像，可以是 .gz .xz .zst 压缩包；写入后用镜像自带的账号登录">
              <input className="input mono" placeholder="https://example.com/os.raw.xz" value={img} onChange={(e) => setImg(e.target.value)} />
            </Field>
          )}
          {!windows && (
            <Field
              label={os === 'dd' ? '注入的密钥（镜像支持 cloud-init 时生效）' : '新系统的 root 密钥'}
              hint={os === 'dd' ? undefined : newKey || defaultKey ? '密码登录会关闭，只能用这个密钥登录' : '会生成一对新密钥存进密钥库，可随时导出私钥'}
            >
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
          )}
          <LoginFields keys={keys} inst={inst} hasAgent={hasAgent} keyId={keyId} setKeyId={setKeyId} pasted={pasted} setPasted={setPasted} saveKey={saveKey} setSaveKey={setSaveKey} />
          {agentOk ? (
            <label className="flex items-center gap-2">
              <input type="checkbox" checked={withAgent} disabled={LOCAL_ORIGIN} onChange={(e) => setWithAgent(e.target.checked)} />
              装好后自动安装 Agent
              {LOCAL_ORIGIN && <span className="text-[12px] text-ink-3">（需用公网地址打开面板）</span>}
            </label>
          ) : (
            <p className="text-[12px] text-ink-3">{windows ? 'Windows' : os === 'dd' ? '自定义镜像' : distro?.name} 不支持自动安装 Agent。</p>
          )}
          {realPort !== defaultPort && (
            <p className="text-[12px] text-ink-3">
              改了端口记得在{' '}
              <a className="link" href={href('/network/security-lists')}>
                安全列表
              </a>{' '}
              放通 {realPort}。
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

  return { items, dialogs, open }
}
