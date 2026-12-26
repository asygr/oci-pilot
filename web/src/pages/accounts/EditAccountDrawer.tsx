import { useEffect, useState } from 'react'
import { KeyRound, Save } from 'lucide-react'
import { AccountSummary, api } from '../../api'
import { useApp } from '../../app/store'
import { errMsg } from '../../lib/hooks'
import { Field } from '../../ui/bits'
import { Drawer } from '../../ui/overlay'
import { AccountKeySelect, useSshKeys } from '../../ui/SshKeySelect'
import { useToast } from '../../ui/toast'
import { DropText, isPem, parseIni } from './keyFiles'

/** `rekey`: open with the key replacement unfolded. */
export function EditAccountDrawer({ account, rekey = false, onClose }: { account: AccountSummary | null; rekey?: boolean; onClose: () => void }) {
  const app = useApp()
  const toast = useToast()
  const [name, setName] = useState('')
  const [note, setNote] = useState('')
  const [ssh, setSsh] = useState('')
  const sshKeys = useSshKeys(Boolean(account))
  const [proxy, setProxy] = useState('')
  const [useAgentProxy, setUseAgentProxy] = useState(false)
  const [compartment, setCompartment] = useState('')
  const [keyOpen, setKeyOpen] = useState(false)
  const [ini, setIni] = useState('')
  const [pem, setPem] = useState('')
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (!account) return
    setName(account.name)
    setNote(account.note ?? '')
    setSsh(account.default_ssh_pub_key ?? '')
    setProxy(account.proxy ?? '')
    setUseAgentProxy(Boolean(account.use_agent_proxy))
    setCompartment(account.compartment_id ?? '')
    setKeyOpen(rekey)
    setIni('')
    setPem('')
  }, [account, rekey])

  const save = async () => {
    if (!account) return
    const p = proxy.trim()
    if (p && !/^(https?|socks5h?):\/\/[^\s]+$/i.test(p)) return toast('代理格式：http://、https://、socks5:// 或 socks5h:// 开头', { isErr: true })
    const newKey = keyOpen && (ini.trim() || pem.trim())
    if (newKey && !(iniOk && isPem(pem))) return toast('更换密钥需要完整的配置文件和私钥', { isErr: true })
    setBusy(true)
    try {
      const res = await api.updateAccount(account.id, {
        name: name.trim(),
        note,
        default_ssh_pub_key: ssh.trim(),
        compartment_id: compartment,
        // Unchanged redacted value is kept server-side.
        proxy: p === (account.proxy ?? '') ? undefined : p,
        use_agent_proxy: useAgentProxy,
        ...(newKey ? { ini_config: ini, private_key_pem: pem } : {}),
      })
      if (res.health) app.mergeHealth([res.health])
      if (res.rekeyed) toast(`密钥已更换，连接正常${res.resumed_jobs ? `，${res.resumed_jobs} 个因密钥失效停下的抢机任务已继续` : ''}`)
      else toast(res.health && p ? `已保存，通过代理连接 OCI 正常（${res.health.latency_ms}ms）` : '已保存')
      app.reloadAccounts()
      onClose()
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

  const parsed = parseIni(ini)
  const iniOk = Boolean(parsed.user && parsed.fingerprint && parsed.tenancy && parsed.region)

  return (
    <Drawer
      open={Boolean(account)}
      onClose={onClose}
      width={560}
      title="编辑账号"
      description={account ? account.tenancy_name || account.name : undefined}
      footer={
        <>
          <button className="btn" onClick={onClose}>
            取消
          </button>
          <button className="btn btn-primary" onClick={save} disabled={busy}>
            <Save /> {busy ? '验证并保存中…' : '保存'}
          </button>
        </>
      }
    >
      <div className="flex flex-col gap-4">
        <div className="grid gap-3 sm:grid-cols-2">
          <Field label="备注名">
            <input className="input" value={name} onChange={(e) => setName(e.target.value)} />
          </Field>
          <Field label="备注">
            <input className="input" value={note} onChange={(e) => setNote(e.target.value)} placeholder="例如：买于 2026-10，用于建站" />
          </Field>
        </div>
        <Field
          label="出口代理"
          hint="支持 http / https / socks5 / socks5h，保存前会先测试一次"
        >
          <input className="input mono" value={proxy} onChange={(e) => setProxy(e.target.value)} placeholder="socks5h://user:pass@1.2.3.4:1080" />
          <label className="mt-2 flex cursor-pointer items-start gap-2 text-[13px]">
            <input type="checkbox" className="mt-0.5" checked={useAgentProxy} onChange={(e) => setUseAgentProxy(e.target.checked)} />
            <span>
              有在线的 Agent 节点时，经节点发出
              <span className="block text-[12px] text-ink-3">节点离线时用上面的代理</span>
            </span>
          </label>
        </Field>
        <Field label="默认 SSH 密钥" hint="这个账号创建实例和抢机时使用，优先于项目默认">
          <AccountKeySelect value={ssh} onChange={setSsh} keys={sshKeys.data ?? []} />
        </Field>
        <Field label="区间 OCID" hint="留空则使用租户根区间">
          <input className="input mono" value={compartment} onChange={(e) => setCompartment(e.target.value)} placeholder={account?.tenancy} />
        </Field>
        <div className={`rounded-lg border border-line p-3.5 ${rekey ? 'order-first' : ''}`}>
          <div className="flex items-center justify-between gap-3">
            <div>
              <div className="font-medium">API 密钥</div>
              <div className="mono text-[12px] text-ink-3">{account?.fingerprint}</div>
            </div>
            <button type="button" className="btn btn-sm" aria-expanded={keyOpen} onClick={() => setKeyOpen((v) => !v)}>
              <KeyRound /> {keyOpen ? '不更换' : '更换密钥'}
            </button>
          </div>
          {keyOpen && (
            <div className="mt-3 space-y-3 border-t border-line pt-3">
              <p className="text-[12px] text-ink-3">
                在 Oracle 控制台「用户设置 › API 密钥」添加一把新的，把它给出的配置和私钥放到这里。账号里的机器绑定、任务和自动化都会保留。
              </p>
              <DropText
                label="OCI 配置"
                value={ini}
                onChange={setIni}
                placeholder={'[DEFAULT]\nuser=ocid1.user.oc1..\nfingerprint=aa:bb:..\ntenancy=ocid1.tenancy.oc1..\nregion=ap-tokyo-1'}
                status={ini.trim() ? { ok: iniOk && parsed.tenancy === account?.tenancy, text: !iniOk ? '配置不完整' : parsed.tenancy !== account?.tenancy ? '这是另一个租户的配置' : '配置正确' } : null}
              />
              <DropText
                label="API 私钥（.pem）"
                value={pem}
                onChange={setPem}
                accept=".pem,.key"
                placeholder={'-----BEGIN PRIVATE KEY-----\n…'}
                status={pem.trim() ? { ok: isPem(pem), text: isPem(pem) ? '私钥格式正确' : '没有找到 BEGIN PRIVATE KEY' } : null}
              />
            </div>
          )}
        </div>
      </div>
    </Drawer>
  )
}
