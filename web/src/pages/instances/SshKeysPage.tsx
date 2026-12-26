import { useState } from 'react'
import { Download, KeyRound, Pencil, Plus, RefreshCw, Star, Trash2, Upload } from 'lucide-react'
import { api, SshKeyInfo } from '../../api'
import { useApp } from '../../app/store'
import { fmtTime } from '../../lib/format'
import { errMsg } from '../../lib/hooks'
import { Badge, Copyable, CopyButton, EmptyState, ErrorBanner, Field, PageHeader, Section } from '../../ui/bits'
import { ConfirmDialog, Dialog } from '../../ui/overlay'
import { useKeyExport, useSshKeys } from '../../ui/SshKeySelect'
import { useToast } from '../../ui/toast'

type Form = { kind: 'generate' | 'import' | 'rename'; id?: string; name: string; privateKey: string; publicKey: string; setDefault: boolean }

export function SshKeysPage() {
  const app = useApp()
  const toast = useToast()
  const keys = useSshKeys()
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
            form.kind === 'generate' ? '已生成密钥，可以在列表里导出私钥' : '已导入密钥',
          )
    if (ok) setForm(null)
  }

  const actions = (
    <>
      <button className="btn" onClick={() => openForm('import')}>
        <Upload /> 导入
      </button>
      <button className="btn btn-primary" onClick={() => openForm('generate')}>
        <Plus /> 生成密钥
      </button>
    </>
  )

  return (
    <>
      <PageHeader
        icon={KeyRound}
        title="SSH 密钥"
        description="登录实例用的密钥。创建实例和抢机时依次使用：手动选择的密钥、账号默认、项目默认；都没有时自动生成一对并保存在这里。私钥加密保存，可以随时导出。"
        actions={
          <>
            <button className="btn" onClick={() => keys.reload()} disabled={keys.loading}>
              <RefreshCw className={keys.loading ? 'animate-spin' : ''} /> 刷新
            </button>
            {list.length > 0 && actions}
          </>
        }
      />
      {keys.error && <ErrorBanner error={keys.error} onRetry={() => keys.reload()} />}

      {keys.data && list.length === 0 && (
        <EmptyState icon={KeyRound} title="还没有 SSH 密钥" action={<div className="flex gap-2">{actions}</div>}>
          生成或导入一个并设为项目默认，之后创建的机器都会用它。不设置也可以，创建机器时会自动生成。
        </EmptyState>
      )}

      {list.length > 0 && (
        <Section pad={false}>
          <div className="overflow-x-auto">
            <table className="tbl">
              <thead>
                <tr>
                  <th>名称</th>
                  <th>指纹</th>
                  <th>私钥</th>
                  <th>创建时间</th>
                  <th className="w-px" />
                </tr>
              </thead>
              <tbody>
                {list.map((k) => (
                  <tr key={k.id}>
                    <td>
                      <span className="font-medium">{k.name}</span> {k.is_default && <Badge tone="good">项目默认</Badge>}
                      <span className="block text-[12px] text-ink-3">
                        {k.algorithm} · {k.source === 'generated' ? '面板生成' : '导入'}
                        {k.account_ids.length > 0 && ` · 账号默认：${k.account_ids.map(app.accountName).join('、')}`}
                      </span>
                    </td>
                    <td>
                      <Copyable value={k.fingerprint} label="指纹" truncate={26} />
                    </td>
                    <td>{k.has_private_key ? <Badge tone="good">已保存</Badge> : <Badge>仅公钥</Badge>}</td>
                    <td className="whitespace-nowrap text-ink-2">{fmtTime(k.created_at)}</td>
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
                      <button className="btn btn-sm" disabled={!k.has_private_key} title={k.has_private_key ? '' : '没有保存私钥'} onClick={() => exportKey(k.id)}>
                        <Download /> 导出私钥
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
        </Section>
      )}
      <p className="mt-3 text-[12px] text-ink-3">
        使用导出的私钥：先执行 <code className="mono">chmod 600 密钥文件</code>，再执行 <code className="mono">ssh -i 密钥文件 ubuntu@公网IP</code>（Oracle Linux 用户名为 opc）。更换默认密钥不影响已经创建的机器。
      </p>

      <Dialog
        open={Boolean(form)}
        title={form?.kind === 'generate' ? '生成 SSH 密钥' : form?.kind === 'import' ? '导入 SSH 密钥' : '重命名密钥'}
        width={520}
        onClose={() => setForm(null)}
        footer={
          <>
            <button className="btn" onClick={() => setForm(null)}>
              取消
            </button>
            <button
              className="btn btn-primary"
              disabled={busy || !form?.name.trim() || (form.kind === 'import' && !form.privateKey.trim() && !form.publicKey.trim())}
              onClick={submit}
            >
              {form?.kind === 'generate' ? '生成' : form?.kind === 'import' ? '导入' : '保存'}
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
