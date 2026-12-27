import { useRef, useState } from 'react'
import { Download, KeyRound, Pencil, Plus, Star, Trash2, Upload } from 'lucide-react'
import { api, FleetInstance, SshKeyInfo } from '../../api'
import { api2 } from '../../api2'
import { useApp } from '../../app/store'
import { fmtTime } from '../../lib/format'
import { errMsg, useAsync } from '../../lib/hooks'
import { href } from '../../lib/router'
import { Badge, Copyable, CopyButton, ErrorBanner, Field, PageHeader, Section } from '../../ui/bits'
import { ConfirmDialog, Dialog } from '../../ui/overlay'
import { findKey, useKeyExport, useSshKeys } from '../../ui/SshKeySelect'
import { useToast } from '../../ui/toast'
import { AccessBadge, keyProblem, LoginFields, loginIncomplete, loginPayload, LoginValue, NO_LOGIN, useAccess } from './access'

type Form = { kind: 'generate' | 'import' | 'rename'; id?: string; name: string; privateKey: string; publicKey: string; setDefault: boolean }

export function SshKeysPage() {
  const keys = useSshKeys()
  return (
    <>
      <PageHeader icon={KeyRound} title="SSH 密钥" description="上传一次私钥，用这把密钥的服务器都能共用。私钥加密保存在面板里。" />
      <div className="space-y-4">
        <KeyLibrary keys={keys} />
        <ServerKeys keys={keys} />
      </div>
    </>
  )
}

/** Every server and the key the panel logs in with. */
function ServerKeys({ keys }: { keys: ReturnType<typeof useSshKeys> }) {
  const app = useApp()
  const toast = useToast()
  const access = useAccess()
  const insts = useAsync(() => api.fleetInstances(), [])
  const [target, setTarget] = useState<FleetInstance | null>(null)
  const [value, setValue] = useState<LoginValue>(NO_LOGIN)
  const [busy, setBusy] = useState(false)
  const lib = keys.data ?? []
  const list = (insts.data ?? []).filter((i) => !/^TERMINAT/.test(i.lifecycle_state)).sort((a, b) => a.display_name.localeCompare(b.display_name))
  const reachable = (i: FleetInstance) => i.lifecycle_state === 'RUNNING' && Boolean(i.public_ip)

  const open = (i: FleetInstance) => {
    setValue({ ...NO_LOGIN, keyId: lib.some((k) => k.has_private_key) ? '' : 'paste' })
    setTarget(i)
  }
  const bind = async () => {
    if (!target) return
    setBusy(true)
    try {
      const l = await api2.testLogin(target.account_id, target.id, target.region, loginPayload(value))
      toast(`「${target.display_name}」登录成功，已绑定密钥「${l.key_name}」`)
      setTarget(null)
      access.reload(true)
      keys.reload(true)
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  return (
    <>
      <Section title={`服务器用的密钥${insts.data ? `（${list.length}）` : ''}`} pad={list.length === 0}>
        {insts.error && <ErrorBanner error={insts.error} onRetry={() => insts.reload()} />}
        {insts.loading && <p className="text-[13px] text-ink-3">正在读取服务器…</p>}
        {insts.data && list.length === 0 && <p className="text-[13px] text-ink-2">还没有服务器。</p>}
        {list.length > 0 && (
          <div className="overflow-x-auto">
            <table className="tbl">
              <thead>
                <tr>
                  <th>服务器</th>
                  <th>登录密钥</th>
                  <th>接入</th>
                  <th className="w-px" />
                </tr>
              </thead>
              <tbody>
                {list.map((i) => {
                  const { login, state } = access.of(i)
                  const made = findKey(lib, i.ssh_authorized_keys)
                  return (
                    <tr key={i.id}>
                      <td>
                        <a className="link font-medium" href={href(`/compute/instances/${i.account_id}/${i.id}`)}>
                          {i.display_name}
                        </a>
                        <span className="block text-[12px] text-ink-3">
                          {app.accountName(i.account_id)} · {i.public_ip ?? '无公网 IP'}
                        </span>
                      </td>
                      <td>
                        {login ? (
                          <>
                            {login.key_name ?? '密钥已从库里删除'}
                            <span className="mono block text-[12px] text-ink-3">
                              {login.user}
                              {login.port !== 22 && `，端口 ${login.port}`}
                            </span>
                          </>
                        ) : made ? (
                          <>
                            {made.name}
                            <span className="block text-[12px] text-ink-3">{made.has_private_key ? '创建时用的，还没有登录过' : '只有公钥，需要补上私钥'}</span>
                          </>
                        ) : (
                          <span className="text-ink-3">库里没有它的私钥</span>
                        )}
                      </td>
                      <td>
                        <AccessBadge state={state} />
                      </td>
                      <td className="text-right">
                        <button className="btn btn-sm whitespace-nowrap" disabled={!reachable(i)} title={reachable(i) ? '' : '需要在运行中，并且有公网 IP'} onClick={() => open(i)}>
                          <KeyRound /> {login ? '更换' : '绑定密钥'}
                        </button>
                      </td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
          </div>
        )}
      </Section>
      <Dialog
        open={Boolean(target)}
        title={`「${target?.display_name ?? ''}」的登录密钥`}
        width={520}
        onClose={() => setTarget(null)}
        footer={
          <>
            <button className="btn" onClick={() => setTarget(null)}>
              取消
            </button>
            <button className="btn btn-primary" disabled={busy || loginIncomplete(value)} onClick={bind}>
              {busy ? '正在登录…' : '测试并绑定'}
            </button>
          </>
        }
      >
        {target && <LoginFields keys={lib} insts={[target]} bound={access.of(target).login} value={value} onChange={setValue} />}
      </Dialog>
    </>
  )
}

/** The key library. */
function KeyLibrary({ keys }: { keys: ReturnType<typeof useSshKeys> }) {
  const app = useApp()
  const toast = useToast()
  const file = useRef<HTMLInputElement>(null)
  const exportKey = useKeyExport()
  const [form, setForm] = useState<Form | null>(null)
  const [del, setDel] = useState<SshKeyInfo | null>(null)
  const [busy, setBusy] = useState(false)
  const list = keys.data ?? []
  const def = list.find((k) => k.is_default)

  const run = async (fn: () => Promise<unknown>, ok: string) => {
    setBusy(true)
    try {
      await fn()
      toast(ok)
      keys.reload(true)
      return true
    } catch (e) {
      toast(errMsg(e), { isErr: true })
      return false
    } finally {
      setBusy(false)
    }
  }

  const openForm = (kind: 'generate' | 'import') => setForm({ kind, name: '', privateKey: '', publicKey: '', setDefault: !def })
  const submit = async () => {
    if (!form) return
    const ok =
      form.kind === 'rename'
        ? await run(() => api.renameSshKey(form.id!, form.name), '已保存')
        : await run(
            () => api.createSshKey({ name: form.name, private_key: form.privateKey, public_key: form.publicKey, set_default: form.setDefault }),
            form.kind === 'generate' ? '已生成密钥，可以在列表里导出私钥' : '已上传密钥',
          )
    if (ok) setForm(null)
  }

  const actions = (
    <>
      <button className="btn" onClick={() => openForm('import')}>
        <Upload /> 上传密钥
      </button>
      <button className="btn btn-primary" onClick={() => openForm('generate')}>
        <Plus /> 生成密钥
      </button>
    </>
  )

  return (
    <>
      <Section
        title={
          <span className="flex items-center gap-2">
            <KeyRound className="h-4 w-4 text-ink-3" /> 密钥库
          </span>
        }
        actions={actions}
        pad={list.length === 0}
      >
        {keys.error && <ErrorBanner error={keys.error} onRetry={() => keys.reload()} />}
        {keys.data && list.length === 0 && (
          <p className="text-[13px] text-ink-2">还没有密钥。不设置也可以，创建机器时会自动生成一对并下载私钥。</p>
        )}
        {list.length > 0 && (
          <div className="overflow-x-auto">
            <table className="tbl">
              <thead>
                <tr>
                  <th>名称</th>
                  <th>私钥</th>
                  <th className="w-px" />
                </tr>
              </thead>
              <tbody>
                {list.map((k) => (
                  <tr key={k.id}>
                    <td>
                      <span className="font-medium">{k.name}</span> {k.is_default && <Badge tone="good">项目默认</Badge>}
                      <span className="block text-[12px] text-ink-3">
                        {k.algorithm} · {k.source === 'generated' ? '面板生成' : '导入'} · {fmtTime(k.created_at)}
                        {k.account_ids.length > 0 && ` · 账号默认：${k.account_ids.map(app.accountName).join('、')}`}
                      </span>
                    </td>
                    <td>
                      {k.has_private_key ? <Badge tone="good">已保存</Badge> : <Badge>只有公钥，不能登录</Badge>}
                      <span className="block text-[12px] text-ink-3">
                        <Copyable value={k.fingerprint} label="指纹" truncate={16} />
                      </span>
                    </td>
                    <td className="whitespace-nowrap text-right">
                      {!k.is_default && (
                        <button className="btn btn-sm" disabled={busy} onClick={() => run(() => api.setDefaultSshKey(k.id), `「${k.name}」已设为项目默认`)}>
                          <Star /> 设为默认
                        </button>
                      )}
                      {k.is_default && (
                        <button className="btn btn-sm" disabled={busy} onClick={() => run(() => api.setDefaultSshKey(null), '已取消项目默认密钥')}>
                          取消默认
                        </button>
                      )}{' '}
                      <button className="btn btn-sm" disabled={!k.has_private_key} title={k.has_private_key ? '下载私钥文件' : '没有保存私钥'} onClick={() => exportKey(k.id)}>
                        <Download /> 导出
                      </button>{' '}
                      <CopyButton text={k.public_key} label="公钥" />
                      <button
                        className="btn btn-sm btn-ghost"
                        aria-label="重命名"
                        onClick={() => setForm({ kind: 'rename', id: k.id, name: k.name, privateKey: '', publicKey: '', setDefault: false })}
                      >
                        <Pencil />
                      </button>
                      <button className="btn btn-sm btn-ghost text-bad" aria-label="删除" onClick={() => setDel(k)}>
                        <Trash2 />
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
        {list.length > 0 && (
          <p className="border-t border-line px-5 py-2.5 text-[12px] text-ink-3">
            登录：<code className="mono">chmod 600 密钥文件 && ssh -i 密钥文件 ubuntu@公网IP</code>（Oracle Linux 用户名是 opc）
          </p>
        )}
      </Section>

      <Dialog
        open={Boolean(form)}
        title={form?.kind === 'generate' ? '生成 SSH 密钥' : form?.kind === 'import' ? '上传 SSH 密钥' : '重命名密钥'}
        width={520}
        onClose={() => setForm(null)}
        footer={
          <>
            <button className="btn" onClick={() => setForm(null)}>
              取消
            </button>
            <button
              className="btn btn-primary"
              disabled={busy || !form?.name.trim() || (form.kind === 'import' && ((!form.privateKey.trim() && !form.publicKey.trim()) || Boolean(keyProblem(form.privateKey))))}
              onClick={submit}
            >
              {form?.kind === 'generate' ? '生成' : '保存'}
            </button>
          </>
        }
      >
        {form && (
          <div className="space-y-3">
            <Field label="名称">
              <input className="input" data-autofocus value={form.name} onChange={(e) => setForm({ ...form, name: e.target.value })} placeholder="例如：主力密钥" />
            </Field>
            {form.kind === 'import' && (
              <>
                <Field label="私钥" hint="支持 OpenSSH 格式和 PEM 格式的 RSA 私钥，不支持带密码的私钥。填了私钥就不用填公钥。">
                  <textarea
                    rows={6}
                    className="textarea mono"
                    value={form.privateKey}
                    onChange={(e) => setForm({ ...form, privateKey: e.target.value })}
                    placeholder="-----BEGIN OPENSSH PRIVATE KEY-----"
                  />
                  <button type="button" className="btn btn-sm mt-2" onClick={() => file.current?.click()}>
                    <Upload /> 选择私钥文件
                  </button>
                  <input
                    ref={file}
                    type="file"
                    className="hidden"
                    aria-label="私钥文件"
                    onChange={(e) => {
                      const f = e.target.files?.[0]
                      e.target.value = ''
                      if (f && f.size < 100_000) f.text().then((text) => setForm({ ...form, privateKey: text, name: form.name || f.name.replace(/\.(key|pem|txt)$/i, '') }))
                      else if (f) toast('文件太大，不像是私钥', { isErr: true })
                    }}
                  />
                  {keyProblem(form.privateKey) && (
                    <p className="mt-2 text-[12px] text-bad" role="alert">
                      {keyProblem(form.privateKey)}
                    </p>
                  )}
                </Field>
                <Field label="公钥" hint="只填公钥也能用来创建机器，但面板里没有私钥可以导出。">
                  <textarea rows={2} className="textarea mono" value={form.publicKey} onChange={(e) => setForm({ ...form, publicKey: e.target.value })} placeholder="ssh-ed25519 AAAA…" />
                </Field>
              </>
            )}
            {form.kind !== 'rename' && (
              <label className="flex items-center gap-2 text-[13px]">
                <input type="checkbox" checked={form.setDefault} onChange={(e) => setForm({ ...form, setDefault: e.target.checked })} /> 设为项目默认密钥
              </label>
            )}
          </div>
        )}
      </Dialog>

      <ConfirmDialog
        open={Boolean(del)}
        title={`删除密钥「${del?.name ?? ''}」`}
        confirmLabel="删除"
        tone="danger"
        busy={busy}
        onClose={() => setDel(null)}
        onConfirm={async () => {
          if (del && (await run(() => api.deleteSshKey(del.id), '已删除'))) setDel(null)
        }}
      >
        <p className="text-ink-2">
          {del?.has_private_key ? '私钥会一起删除。如果还有机器在用它，请先导出私钥，否则将无法再登录那些机器。' : '只会从面板里删除这个公钥，不影响已经创建的机器。'}
        </p>
      </ConfirmDialog>
    </>
  )
}
