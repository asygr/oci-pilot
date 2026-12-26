import { useRef, useState } from 'react'
import { AlertTriangle, CheckCircle2, CircleDashed, Copy, KeyRound, Upload } from 'lucide-react'
import { AgentView, api, FleetInstance, SshKeyInfo } from '../../api'
import { api2, InstanceLogin } from '../../api2'
import { fmtTime } from '../../lib/format'
import { asArray, copyText, errMsg, useAsync } from '../../lib/hooks'
import { Badge, Field, Section } from '../../ui/bits'
import { Select } from '../../ui/Select'
import { findKey, useKeyExport } from '../../ui/SshKeySelect'
import { useToast } from '../../ui/toast'

/** How the panel can get into a machine. */
export type AccessState = 'agent' | 'offline' | 'login' | 'none'
export const ACCESS_LABEL: Record<AccessState, string> = { agent: 'Agent 在线', offline: 'Agent 离线', login: '有登录凭据', none: '未接入' }

/** Same rule as the backend: the OCID an agent reports decides, the IP only when it reports none. */
const runsOn = (a: AgentView, i: FleetInstance) =>
  a.metrics?.instance_id ? a.metrics.instance_id === i.id : Boolean(i.public_ip) && a.metrics?.public_ip === i.public_ip

/** Bound logins and agents, matched to instances. */
export function useAccess(enabled = true) {
  const { data, reload } = useAsync(async () => {
    if (!enabled) return { logins: [] as InstanceLogin[], agents: [] as AgentView[] }
    const [l, a] = await Promise.all([api2.listLogins().catch((): InstanceLogin[] => []), api.listAgents().catch((): AgentView[] => [])])
    return { logins: asArray(l), agents: asArray(a) }
  }, [enabled])
  const of = (i: FleetInstance) => {
    const agents = data?.agents ?? []
    const agent = agents.find((a) => a.online && runsOn(a, i)) ?? agents.find((a) => a.instance_id === i.id)
    const login = data?.logins.find((l) => l.instance_id === i.id)
    const state: AccessState = agent?.online ? 'agent' : login ? 'login' : agent ? 'offline' : 'none'
    return { state, agent, login, canExec: Boolean(agent?.online && !agent.metrics?.exec_off) }
  }
  return { of, reload }
}

export function AccessBadge({ state }: { state: AccessState }) {
  const Icon = state === 'agent' ? CheckCircle2 : state === 'login' ? KeyRound : state === 'offline' ? AlertTriangle : CircleDashed
  const tone = state === 'agent' ? 'text-good' : state === 'login' ? 'text-accent' : state === 'offline' ? 'text-warn' : 'text-ink-3'
  return (
    <span className="inline-flex items-center gap-1 whitespace-nowrap text-ink-2">
      <Icon className={`h-3.5 w-3.5 flex-none ${tone}`} /> {ACCESS_LABEL[state]}
    </span>
  )
}

/** What is wrong with a pasted/uploaded key, if it is clearly not usable. */
export function keyProblem(text: string): string | null {
  const t = text.trim()
  if (!t) return null
  if (/^(ssh-|ecdsa-|sk-)/.test(t) || t.includes('PUBLIC KEY')) return '这是公钥，不能用来登录，也推不出私钥。请提供配对的私钥：不带 .pub 的那个文件，或创建实例时下载的 .key 文件。'
  if (t.startsWith('PuTTY-User-Key-File')) return '这是 PuTTY 的 .ppk 格式。请用 PuTTYgen 打开后选 Conversions › Export OpenSSH key 再上传。'
  if (!t.includes('PRIVATE KEY')) return '这不是私钥，内容应以 -----BEGIN … PRIVATE KEY----- 开头。'
  if (t.includes('ENCRYPTED')) return '私钥有密码保护，请先用 ssh-keygen -p 去掉密码。'
  return null
}

export type LoginValue = { keyId: string; text: string; user: string; port: string }
export const NO_LOGIN: LoginValue = { keyId: '', text: '', user: '', port: '' }
export const loginPayload = (v: LoginValue) => ({
  ...(v.keyId === 'paste' ? { private_key: v.text } : v.keyId ? { key_id: v.keyId } : {}),
  ...(v.user.trim() ? { username: v.user.trim() } : {}),
  ...(Number(v.port) > 0 ? { port: Number(v.port) } : {}),
})
export const loginIncomplete = (v: LoginValue) => v.keyId === 'paste' && (!v.text.trim() || Boolean(keyProblem(v.text)))

/** Pick, paste or upload the private key for the system that is on the machine now. */
export function LoginFields({
  keys,
  insts,
  bound,
  value,
  onChange,
}: {
  keys: SshKeyInfo[]
  insts: FleetInstance[]
  bound?: InstanceLogin
  value: LoginValue
  onChange: (v: LoginValue) => void
}) {
  const file = useRef<HTMLInputElement>(null)
  const usable = keys.filter((k) => k.has_private_key)
  const launched = insts.length === 1 ? findKey(keys, insts[0].ssh_authorized_keys) : undefined
  const set = (p: Partial<LoginValue>) => onChange({ ...value, ...p })
  const problem = value.keyId === 'paste' ? keyProblem(value.text) : null
  const auto = bound ? `已绑定的「${bound.key_name ?? '密钥'}」` : launched?.has_private_key ? `创建时的「${launched.name}」` : '自动从密钥库里试'
  return (
    <div className="space-y-3">
      {usable.length === 0 && (
        <p className="rounded-md bg-surface-2 px-3 py-2 text-[12px] text-ink-2">
          {launched ? `密钥库里的「${launched.name}」只有公钥，不能用来登录。` : '密钥库里还没有私钥。'}
          请提供{insts.length > 1 ? '这些机器' : '这台机器'}的私钥，登录成功后会加密保存并绑定，以后不用再填。
        </p>
      )}
      <Field label="登录用的私钥">
        <Select value={value.keyId} onChange={(e) => set({ keyId: e.target.value })}>
          {usable.length > 0 && <option value="">{auto}</option>}
          {usable.map((k) => (
            <option key={k.id} value={k.id}>
              {k.name}
            </option>
          ))}
          <option value="paste">粘贴或上传私钥…</option>
        </Select>
        {value.keyId === 'paste' && (
          <div className="mt-2 space-y-2">
            <textarea
              className="textarea mono text-[12px]"
              rows={5}
              spellCheck={false}
              aria-label="私钥内容"
              placeholder="-----BEGIN OPENSSH PRIVATE KEY-----"
              value={value.text}
              onChange={(e) => set({ text: e.target.value })}
            />
            <div className="flex flex-wrap items-center gap-2 text-[12px] text-ink-3">
              <button type="button" className="btn btn-sm" onClick={() => file.current?.click()}>
                <Upload /> 上传文件
              </button>
              登录成功后才保存，并绑定到机器
              <input
                ref={file}
                type="file"
                className="hidden"
                aria-label="私钥文件"
                onChange={(e) => {
                  const f = e.target.files?.[0]
                  e.target.value = ''
                  if (f && f.size < 100_000) f.text().then((text) => set({ text }))
                  else if (f) set({ text: '文件太大' })
                }}
              />
            </div>
            {problem && (
              <p className="flex items-start gap-1.5 text-[12px] text-bad" role="alert">
                <AlertTriangle className="mt-0.5 h-3.5 w-3.5 flex-none" /> {problem}
              </p>
            )}
          </div>
        )}
      </Field>
      <div className="grid grid-cols-2 gap-3">
        <Field label="用户名">
          <input className="input" autoComplete="off" placeholder={bound?.user ?? '自动（ubuntu / opc / root）'} value={value.user} onChange={(e) => set({ user: e.target.value })} />
        </Field>
        <Field label="SSH 端口">
          <input className="input" type="number" min={1} max={65535} placeholder={String(bound?.port ?? 22)} value={value.port} onChange={(e) => set({ port: e.target.value })} />
        </Field>
      </div>
    </div>
  )
}

/** One command to run on the machine: installs the agent without giving the panel any key. */
export function InstallCommand({ inst, serverUrl }: { inst: FleetInstance; serverUrl: string }) {
  const toast = useToast()
  const [cmd, setCmd] = useState('')
  const [busy, setBusy] = useState(false)
  const make = async () => {
    setBusy(true)
    try {
      const r = await api.createAgent({ name: inst.display_name, account_id: inst.account_id, instance_id: inst.id, server_url: serverUrl })
      setCmd(`sudo ${r.install_cmd}`)
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }
  if (!cmd)
    return (
      <div className="space-y-3">
        <p className="text-ink-2">用你平时的方式登录这台机器，粘贴一段命令执行即可。私钥不经过面板，装好后重装、监控、远程命令都走 Agent。</p>
        <button type="button" className="btn btn-primary" disabled={busy} onClick={make}>
          {busy ? '生成中…' : '生成安装命令'}
        </button>
      </div>
    )
  return (
    <div className="space-y-2">
      <div className="flex items-center justify-between gap-2">
        <span className="text-ink-2">在「{inst.display_name}」上执行：</span>
        <button type="button" className="btn btn-sm" onClick={() => copyText(cmd).then(() => toast('已复制安装命令'))}>
          <Copy /> 复制
        </button>
      </div>
      <pre className="mono max-h-48 overflow-auto rounded-lg border border-line bg-surface-2 p-2.5 text-[11px] whitespace-pre-wrap break-all">{cmd}</pre>
      <p className="text-[12px] text-ink-3">命令里带有这台机器专用的令牌，不要发给别人。执行后几秒内就会显示「Agent 在线」。</p>
    </div>
  )
}

/** Instance › 连接: the login the panel has for this machine. */
export function LoginCard({ inst, access }: { inst: FleetInstance; access: ReturnType<typeof useAccess> }) {
  const toast = useToast()
  const exportKey = useKeyExport()
  const { data } = useAsync(() => api.listSshKeys(), [])
  const keys = asArray(data)
  const { state, login, agent } = access.of(inst)
  const [edit, setEdit] = useState(false)
  const [value, setValue] = useState<LoginValue>(NO_LOGIN)
  const [busy, setBusy] = useState(false)
  const reachable = inst.lifecycle_state === 'RUNNING' && Boolean(inst.public_ip)

  const start = () => {
    setValue({ ...NO_LOGIN, keyId: keys.some((k) => k.has_private_key) ? '' : 'paste' })
    setEdit(true)
  }
  const test = async (v: LoginValue) => {
    setBusy(true)
    try {
      const l = await api2.testLogin(inst.account_id, inst.id, inst.region, loginPayload(v))
      toast(`登录成功，已绑定：${l.user}，密钥「${l.key_name}」`)
      setEdit(false)
      access.reload(true)
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }
  const unbind = () =>
    api2
      .unbindLogin(inst.account_id, inst.id)
      .then(() => (toast('已解绑，密钥还在密钥库里'), access.reload(true)))
      .catch((e) => toast(errMsg(e), { isErr: true }))

  return (
    <Section title="面板接入">
      <div className="mb-3 flex flex-wrap items-center gap-x-3 gap-y-1">
        <AccessBadge state={state} />
        {agent?.metrics?.exec_off && <Badge>已关闭远程命令</Badge>}
      </div>
      {login ? (
        <dl className="mb-3 grid grid-cols-[72px_1fr] gap-y-1.5 text-[13px]">
          <dt className="text-ink-3">密钥</dt>
          <dd>{login.key_name ?? '已从密钥库删除'}</dd>
          <dt className="text-ink-3">用户</dt>
          <dd className="mono">{login.user}</dd>
          <dt className="text-ink-3">端口</dt>
          <dd className="mono">{login.port}</dd>
          <dt className="text-ink-3">上次成功</dt>
          <dd>{fmtTime(login.verified_at)}</dd>
        </dl>
      ) : (
        !edit && <p className="mb-3 text-ink-2">还没有绑定登录凭据。绑定后，安装 Agent、DD 重装时不用再提供私钥。</p>
      )}
      {edit && (
        <div className="mb-3">
          <LoginFields keys={keys} insts={[inst]} bound={login} value={value} onChange={setValue} />
        </div>
      )}
      <div className="flex flex-wrap gap-2">
        {edit ? (
          <>
            <button className="btn btn-sm btn-primary" disabled={busy || !reachable || loginIncomplete(value)} onClick={() => test(value)}>
              {busy ? '正在登录…' : '测试并绑定'}
            </button>
            <button className="btn btn-sm" disabled={busy} onClick={() => setEdit(false)}>
              取消
            </button>
          </>
        ) : (
          <>
            {login && (
              <button className="btn btn-sm" disabled={busy || !reachable} onClick={() => test(NO_LOGIN)}>
                {busy ? '正在登录…' : '测试连接'}
              </button>
            )}
            <button className="btn btn-sm" disabled={busy || !reachable} onClick={start}>
              <KeyRound /> {login ? '更换' : '绑定凭据'}
            </button>
            {login?.key_name && (
              <button className="btn btn-sm" onClick={() => exportKey(login.key_id)}>
                导出私钥
              </button>
            )}
            {login && (
              <button className="btn btn-sm btn-ghost" disabled={busy} onClick={unbind}>
                解绑
              </button>
            )}
          </>
        )}
      </div>
      {!reachable && <p className="mt-2 text-[12px] text-ink-3">实例需要在运行中，并且有公网 IP。</p>}
    </Section>
  )
}
