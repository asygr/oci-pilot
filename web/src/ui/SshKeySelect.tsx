import { api, SshKeyInfo } from '../api'
import { downloadFile, errMsg, useAsync } from '../lib/hooks'
import { useToast } from './toast'
import { Select } from './Select'

/** Algorithm + key data: the comment at the end of the line does not matter. */
export const keyBody = (line: string) => line.trim().split(/\s+/).slice(0, 2).join(' ')
export const findKey = (keys: SshKeyInfo[], publicKey?: string | null) =>
  publicKey ? keys.find((k) => publicKey.split('\n').some((l) => keyBody(l) === keyBody(k.public_key))) : undefined

export const useSshKeys = (enabled = true) => useAsync<SshKeyInfo[]>(() => (enabled ? api.listSshKeys() : Promise.resolve([])), [enabled])

/** Save the private key of a library key as a file. */
export function useKeyExport() {
  const toast = useToast()
  return async (id: string) => {
    try {
      const k = await api.exportSshKey(id)
      downloadFile(k.filename, k.private_key, 'application/octet-stream')
      return k.filename
    } catch (e) {
      toast(`导出私钥失败：${errMsg(e)}`, { isErr: true })
      return null
    }
  }
}

const DEFAULT = ''
const AUTO = 'auto'
const PASTE = 'paste'

export type SshChoice = { mode: string; text: string }
export const NO_CHOICE: SshChoice = { mode: DEFAULT, text: '' }
/** Request fields for a choice; empty = let the panel apply the defaults. */
export const choicePayload = (c: SshChoice): { ssh_key_id?: string; ssh_public_key?: string } =>
  c.mode === PASTE ? { ssh_public_key: c.text.trim() || undefined } : c.mode === DEFAULT ? {} : { ssh_key_id: c.mode }
export const choiceIncomplete = (c: SshChoice) => c.mode === PASTE && !c.text.trim()

/** Key picker for launching instances. `accountKeys`: default public keys of the selected accounts. */
export function SshKeySelect({
  value,
  onChange,
  keys,
  accountKeys,
}: {
  value: SshChoice
  onChange: (v: SshChoice) => void
  keys: SshKeyInfo[]
  accountKeys: (string | null | undefined)[]
}) {
  const panel = keys.find((k) => k.is_default)
  const fallback = panel ? `项目默认：${panel.name}` : '自动生成新密钥'
  const own = accountKeys.filter(Boolean)
  const sole = accountKeys.length === 1 && own.length === 1
  const label = sole
    ? `默认（账号默认：${findKey(keys, own[0])?.name ?? '自定义公钥'}）`
    : own.length
      ? `默认（优先用各账号自己的，其余用${fallback}）`
      : `默认（${fallback}）`
  const generates = value.mode === AUTO || (value.mode === DEFAULT && !panel && own.length < Math.max(1, accountKeys.length))
  return (
    <>
      <Select className="select" value={value.mode} onChange={(e) => onChange({ ...value, mode: e.target.value })} aria-label="SSH 密钥">
        <option value={DEFAULT}>{label}</option>
        {keys.map((k) => (
          <option key={k.id} value={k.id}>
            {k.name}
            {k.has_private_key ? '' : '（仅公钥）'}
          </option>
        ))}
        <option value={AUTO}>自动生成新密钥</option>
        <option value={PASTE}>粘贴其他公钥…</option>
      </Select>
      {value.mode === PASTE && (
        <textarea
          rows={3}
          className="textarea mono mt-2"
          value={value.text}
          onChange={(e) => onChange({ ...value, text: e.target.value })}
          placeholder="ssh-ed25519 AAAA…"
          aria-label="SSH 公钥"
        />
      )}
      {generates && <p className="field-hint">创建时会生成一对新密钥，私钥自动下载，也可以随时在「SSH 密钥」页导出。</p>}
    </>
  )
}

/** Picker for an account's own default key; the value is the public key text ('' = follow the panel default). */
export function AccountKeySelect({ value, onChange, keys }: { value: string; onChange: (v: string) => void; keys: SshKeyInfo[] }) {
  const panel = keys.find((k) => k.is_default)
  const hit = value.trim().includes('\n') ? undefined : findKey(keys, value)
  const mode = hit ? hit.id : value ? PASTE : DEFAULT
  return (
    <>
      <Select
        className="select"
        value={mode}
        onChange={(e) => {
          const m = e.target.value
          // A single space keeps the "paste" box open while it is still empty; it is trimmed on save.
          onChange(m === DEFAULT ? '' : m === PASTE ? ' ' : (keys.find((k) => k.id === m)?.public_key ?? ''))
        }}
        aria-label="默认 SSH 密钥"
      >
        <option value={DEFAULT}>跟随项目默认（{panel ? panel.name : '未设置，创建时自动生成'}）</option>
        {keys.map((k) => (
          <option key={k.id} value={k.id}>
            {k.name}
          </option>
        ))}
        <option value={PASTE}>自定义公钥…</option>
      </Select>
      {mode === PASTE && (
        <textarea rows={3} className="textarea mono mt-2" value={value.trimStart()} onChange={(e) => onChange(e.target.value || ' ')} placeholder="ssh-ed25519 AAAA…" aria-label="SSH 公钥" />
      )}
    </>
  )
}
