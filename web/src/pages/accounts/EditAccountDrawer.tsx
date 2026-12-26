import { useEffect, useState } from 'react'
import { Save } from 'lucide-react'
import { AccountSummary, api } from '../../api'
import { useApp } from '../../app/store'
import { errMsg } from '../../lib/hooks'
import { Field } from '../../ui/bits'
import { Drawer } from '../../ui/overlay'
import { AccountKeySelect, useSshKeys } from '../../ui/SshKeySelect'
import { useToast } from '../../ui/toast'

export function EditAccountDrawer({ account, onClose }: { account: AccountSummary | null; onClose: () => void }) {
  const app = useApp()
  const toast = useToast()
  const [name, setName] = useState('')
  const [note, setNote] = useState('')
  const [ssh, setSsh] = useState('')
  const sshKeys = useSshKeys(Boolean(account))
  const [proxy, setProxy] = useState('')
  const [useAgentProxy, setUseAgentProxy] = useState(false)
  const [compartment, setCompartment] = useState('')
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (!account) return
    setName(account.name)
    setNote(account.note ?? '')
    setSsh(account.default_ssh_pub_key ?? '')
    setProxy(account.proxy ?? '')
    setUseAgentProxy(Boolean(account.use_agent_proxy))
    setCompartment(account.compartment_id ?? '')
  }, [account])

  const save = async () => {
    if (!account) return
    const p = proxy.trim()
    if (p && !/^(https?|socks5h?):\/\/[^\s]+$/i.test(p)) return toast('代理格式：http://、https://、socks5:// 或 socks5h:// 开头', { isErr: true })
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
      })
      if (res.health) app.mergeHealth([res.health])
      toast(res.health && p ? `已保存，通过代理连接 OCI 正常（${res.health.latency_ms}ms）` : '已保存')
      app.reloadAccounts()
      onClose()
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setBusy(false)
    }
  }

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
      <div className="space-y-4">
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
          hint="这个账号的全部 OCI API 请求都经过该代理，避免多个账号从同一 IP 调用。支持 http / https / socks5 / socks5h，可带用户名密码。保存前会先通过代理探测一次。"
        >
          <input className="input mono" value={proxy} onChange={(e) => setProxy(e.target.value)} placeholder="socks5h://user:pass@1.2.3.4:1080" />
          <label className="mt-2 flex cursor-pointer items-start gap-2 text-[13px]">
            <input type="checkbox" className="mt-0.5" checked={useAgentProxy} onChange={(e) => setUseAgentProxy(e.target.checked)} />
            <span>
              优先通过本账号在线 Agent 转发 API 请求
              <span className="block text-[12px] text-ink-3">在「节点控制」中将一台机器绑定到此账号后，请求自动走该机器原生区 IP；节点离线时自动回退上方代理或直连。</span>
            </span>
          </label>
        </Field>
        <Field label="默认 SSH 密钥" hint="这个账号创建实例和抢机时使用，优先于项目默认">
          <AccountKeySelect value={ssh} onChange={setSsh} keys={sshKeys.data ?? []} />
        </Field>
        <Field label="区间 OCID" hint="留空则使用租户根区间">
          <input className="input mono" value={compartment} onChange={(e) => setCompartment(e.target.value)} placeholder={account?.tenancy} />
        </Field>
      </div>
    </Drawer>
  )
}
