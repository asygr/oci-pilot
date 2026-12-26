import { useEffect, useState } from 'react'
import { Cpu, HardDriveDownload, KeyRound } from 'lucide-react'
import { api, FleetInstance, SshKeyInfo } from '../../api'
import { api2 } from '../../api2'
import { shortAd } from '../../lib/format'
import { asArray, errMsg } from '../../lib/hooks'
import { href, navigate } from '../../lib/router'
import { MenuItem } from '../../ui/Menu'
import { Field } from '../../ui/bits'
import { Dialog } from '../../ui/overlay'
import { Select } from '../../ui/Select'
import { useToast } from '../../ui/toast'
import { useAccountInstances } from '../network/ReservedIpsPage'
import { ACCESS_LABEL, InstallCommand, LoginFields, loginIncomplete, loginPayload, LoginValue, NO_LOGIN, useAccess } from './access'
// Same file the backend validates against (src/reinstall.rs).
import catalog from '../../../../src/reinstall_systems.json'

export const LOCAL_ORIGIN = /^https?:\/\/(localhost|127\.|10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(window.location.origin)

type Distro = { key: string; name: string; versions: string[]; default: string; agent: boolean }
const LINUX: Distro[] = catalog.linux
const WIN_IMAGES: { name: string; arm64: boolean }[] = catalog.windows.images
const WIN_LANGS: { key: string; name: string }[] = catalog.windows.langs
const isArm = (shape: string) => /\.A\d/.test(shape)

type Mode = 'agent' | 'dd' | 'key'
type How = 'ssh' | 'cmd'

/** "Install agent" (one or many machines), "DD reinstall" and "write a new key" for instances that already exist. */
export function useRemoteActions() {
  const toast = useToast()
  const [mode, setMode] = useState<Mode | null>(null)
  const [insts, setInsts] = useState<FleetInstance[]>([])
  const inst = insts[0] ?? null
  const [keys, setKeys] = useState<SshKeyInfo[]>([])
  const [login, setLogin] = useState<LoginValue>(NO_LOGIN)
  const [how, setHow] = useState<How>('ssh')
  const [helper, setHelper] = useState('')
  const access = useAccess(Boolean(mode))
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
        setKeys(asArray(ks))
        // No private key in the library: go straight to providing one.
        if (!asArray(ks).some((k) => k.has_private_key)) setLogin((l) => (l.keyId ? l : { ...l, keyId: 'paste' }))
      },
      () => setKeys([]),
    )
  }, [inst])

  const peers = useAccountInstances(mode === 'key' && inst ? inst.account_id : '', inst?.region ?? '')
  const helpers = (peers ?? [])
    .filter((i) => inst && i.id !== inst.id && i.availability_domain === inst.availability_domain && i.lifecycle_state === 'RUNNING' && i.public_ip)
    .map((i) => ({ i, a: access.of({ ...i, account_id: inst?.account_id ?? '', account_name: '' }) }))

  const openMany = (m: Mode, list: FleetInstance[]) => {
    setMode(m)
    setInsts(list)
    setLogin(NO_LOGIN)
    setHow('ssh')
    setHelper('')
    setConfirm('')
    setWinPass('')
    setPort('')
    setWithAgent(!LOCAL_ORIGIN)
  }
  const open = (m: Mode, i: FleetInstance) => openMany(m, [i])
  const close = () => (setMode(null), setInsts([]))

  const items = (i: FleetInstance, b: boolean): MenuItem[] => {
    const off = b || i.lifecycle_state !== 'RUNNING' || !i.public_ip
    return [
      {
        label: '安装 Agent',
        icon: Cpu,
        disabled: off,
        hint: '监控、远程命令、换 IP 不失联',
        onSelect: () => open('agent', i),
      },
      {
        label: 'DD 重装系统',
        icon: HardDriveDownload,
        disabled: off,
        hint: '换 Debian / Ubuntu 等',
        onSelect: () => open('dd', i),
      },
      {
        label: '找回登录（私钥丢了）',
        icon: KeyRound,
        disabled: off,
        hint: '写入一把新密钥，保留数据，需停机几分钟',
        onSelect: () => open('key', i),
      },
    ]
  }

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
      if (mode === 'agent' && insts.length > 1) {
        const failed: string[] = []
        for (const i of insts) {
          await api2.installAgentOn(i.account_id, i.id, i.region, { server_url, ...loginPayload(login) }).catch((e) => failed.push(`${i.display_name}：${errMsg(e)}`))
        }
        const ok = insts.length - failed.length
        if (ok) toast(`已开始给 ${ok} 台机器安装 Agent，每台一个后台任务`)
        if (failed.length) toast(`${failed.length} 台没有开始。${failed.slice(0, 3).join('；')}`, { isErr: true })
        close()
        if (ok) navigate('/compute/tasks?kind=AGENT_INSTALL')
        return
      }
      const task =
        mode === 'agent'
          ? await api2.installAgentOn(inst.account_id, inst.id, inst.region, {
              server_url,
              ...loginPayload(login),
            })
          : mode === 'key'
            ? await api2.injectKey(inst.account_id, inst.id, inst.region, { helper_id: helper, install_agent: withAgent, server_url, confirm })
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
              login: loginPayload(login),
            })
      toast(mode === 'agent' ? '已开始安装 Agent，进度在后台任务里' : mode === 'key' ? '已开始写入新密钥，进度在后台任务里' : '已开始重装，通常 10–30 分钟，进度在后台任务里')
      close()
      navigate(`/compute/tasks?view=${encodeURIComponent(task.id)}`)
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  const now = inst ? access.of(inst) : null
  const viaAgent = Boolean(now?.canExec)
  const loginOk = !loginIncomplete(login)
  const named = confirm.trim() === inst?.display_name
  const ddIncomplete = (windows && winPass.length < 8) || (os === 'dd' && !/^https?:\/\/\S+$/.test(img.trim()))
  const ready =
    inst &&
    !busy &&
    (mode === 'agent' ? !LOCAL_ORIGIN && loginOk && (insts.length > 1 || now?.state !== 'agent') : mode === 'key' ? Boolean(helper) && named : (viaAgent || loginOk) && !ddIncomplete && named)
  const usable = keys.filter((k) => k.has_private_key)
  const defaultKey = usable.find((k) => k.is_default)

  const dialogs = (
    <Dialog
      open={Boolean(inst && mode)}
      title={mode === 'agent' ? `安装 Agent · ${insts.length > 1 ? `${insts.length} 台机器` : (inst?.display_name ?? '')}` : `${mode === 'key' ? '找回登录' : 'DD 重装系统'} · ${inst?.display_name ?? ''}`}
      width={540}
      tone={mode === 'dd' ? 'danger' : undefined}
      onClose={close}
      footer={
        <>
          <button className="btn" onClick={close}>
            取消
          </button>
          {!(mode === 'agent' && how === 'cmd') && (
            <button className={mode === 'agent' ? 'btn btn-primary' : 'btn btn-danger'} disabled={!ready} onClick={submit}>
              {busy ? '提交中…' : mode === 'dd' ? '清空磁盘并重装' : mode === 'key' ? '关机并写入新密钥' : '安装'}
            </button>
          )}
        </>
      }
    >
      {inst && mode === 'agent' && (
        <div className="space-y-4">
          {LOCAL_ORIGIN && <p className="rounded-md bg-warn-soft px-3 py-2 text-warn">当前用内网地址打开面板，服务器连不回来。请用公网地址打开面板再安装。</p>}
          {insts.length > 1 ? (
            <p className="text-ink-2">
              逐台登录并安装：{insts.slice(0, 5).map((i) => i.display_name).join('、')}
              {insts.length > 5 && ` 等 ${insts.length} 台`}。登录成功的机器会绑定这把密钥。
            </p>
          ) : now?.state === 'agent' ? (
            <p className="rounded-md bg-surface-2 px-3 py-2 text-ink-2">这台机器的 Agent 已经在线，不用再装。</p>
          ) : (
            <div className="seg">
              <button type="button" aria-pressed={how === 'ssh'} onClick={() => setHow('ssh')}>
                面板用私钥登录安装
              </button>
              <button type="button" aria-pressed={how === 'cmd'} onClick={() => setHow('cmd')}>
                我自己登录执行命令
              </button>
            </div>
          )}
          {(insts.length > 1 || now?.state !== 'agent') &&
            (how === 'cmd' ? (
              <InstallCommand key={inst.id} inst={inst} serverUrl={server_url} />
            ) : (
              <>
                <LoginFields keys={keys} insts={insts} bound={insts.length === 1 ? now?.login : undefined} value={login} onChange={setLogin} />
                {insts.length === 1 && (
                  <p className="text-[12px] text-ink-3">
                    私钥找不到了？{' '}
                    <button type="button" className="link" onClick={() => open('key', inst)}>
                      写入一把新密钥
                    </button>
                    （保留数据，需停机几分钟）
                  </p>
                )}
              </>
            ))}
        </div>
      )}
      {inst && mode === 'key' && (
        <div className="space-y-4">
          <p className="rounded-md bg-warn-soft px-3 py-2 text-warn">「{inst.display_name}」会关机约 5–10 分钟，期间服务中断。数据和公网 IP 保留，原来的密钥继续有效。</p>
          <p className="text-ink-2">面板生成一对新密钥，把这台机器的系统盘临时挂到辅助机上写入公钥，再装回去开机。私钥存进密钥库并绑定到这台机器。中途出错会自动把系统盘装回。</p>
          <Field label={`辅助机（同在 ${shortAd(inst.availability_domain)}，面板能控制）`} hint="面板需要能登录辅助机：装了 Agent、绑定了凭据，或密钥库里有它的私钥">
            <Select value={helper} onChange={(e) => setHelper(e.target.value)} disabled={!peers}>
              <option value="">{!peers ? '加载中…' : helpers.length ? '选择辅助机…' : '同可用域里没有其他运行中的机器'}</option>
              {helpers.map(({ i, a }) => (
                <option key={i.id} value={i.id}>
                  {i.display_name} · {i.public_ip}（{ACCESS_LABEL[a.state]}）
                </option>
              ))}
            </Select>
          </Field>
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={withAgent} disabled={LOCAL_ORIGIN} onChange={(e) => setWithAgent(e.target.checked)} />
            完成后安装 Agent
            {LOCAL_ORIGIN && <span className="text-[12px] text-ink-3">（需用公网地址打开面板）</span>}
          </label>
          <Field label={`输入实例名称「${inst.display_name}」确认`}>
            <input className="input" value={confirm} onChange={(e) => setConfirm(e.target.value)} />
          </Field>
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
          {viaAgent ? (
            <p className="rounded-md bg-surface-2 px-3 py-2 text-ink-2">这台机器的 Agent 在线，直接通过 Agent 执行，不需要私钥。</p>
          ) : (
            <LoginFields keys={keys} insts={insts} bound={now?.login} value={login} onChange={setLogin} />
          )}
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

  return { items, dialogs, open, openMany }
}
