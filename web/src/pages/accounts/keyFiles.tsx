import { useState } from 'react'
import { CheckCircle2, Upload, XCircle } from 'lucide-react'

export function parseIni(text: string) {
  const out: Record<string, string> = {}
  for (const line of text.split(/\r?\n/)) {
    const t = line.trim()
    if (!t || t.startsWith('#') || t.startsWith('[')) continue
    const i = t.indexOf('=')
    if (i > 0) out[t.slice(0, i).trim().toLowerCase()] = t.slice(i + 1).split('#')[0].trim()
  }
  return out
}

export const isPem = (s: string) => /BEGIN (RSA )?PRIVATE KEY/.test(s)

export function DropText({
  label,
  value,
  onChange,
  placeholder,
  accept,
  status,
}: {
  label: string
  value: string
  onChange: (v: string) => void
  placeholder: string
  accept?: string
  status?: { ok: boolean; text: string } | null
}) {
  const [over, setOver] = useState(false)
  const read = (f?: File) => f && f.text().then(onChange)
  return (
    <div
      onDragOver={(e) => {
        e.preventDefault()
        setOver(true)
      }}
      onDragLeave={() => setOver(false)}
      onDrop={(e) => {
        e.preventDefault()
        setOver(false)
        read(e.dataTransfer.files[0])
      }}
    >
      <div className="mb-1.5 flex items-center justify-between">
        <span className="field-label mb-0">{label}</span>
        <label className="link inline-flex cursor-pointer items-center gap-1 text-[12px]">
          <Upload className="h-3 w-3" /> 选择文件
          <input type="file" accept={accept} className="hidden" onChange={(e) => read(e.target.files?.[0])} />
        </label>
      </div>
      <textarea
        rows={7}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        className={`textarea mono ${over ? 'border-accent' : ''}`}
        style={{ fontSize: 11.5 }}
      />
      {status && (
        <p className={`mt-1 flex items-center gap-1 text-[12px] ${status.ok ? 'text-good' : 'text-warn'}`}>
          {status.ok ? <CheckCircle2 className="h-3 w-3" /> : <XCircle className="h-3 w-3" />}
          {status.text}
        </p>
      )}
    </div>
  )
}
