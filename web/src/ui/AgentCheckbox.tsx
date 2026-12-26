import { LOCAL_ORIGIN } from '../lib/panel'

/** "Install the agent": impossible while the panel is open on an address machines cannot reach. */
export function AgentCheckbox({ checked, onChange, label = '安装 Agent' }: { checked: boolean; onChange: (v: boolean) => void; label?: string }) {
  return (
    <label className="flex cursor-pointer items-center gap-1.5 text-[13px]">
      <input type="checkbox" checked={checked && !LOCAL_ORIGIN} disabled={LOCAL_ORIGIN} onChange={(e) => onChange(e.target.checked)} />
      {label}
      {LOCAL_ORIGIN && <span className="text-[12px] text-ink-3">（需用公网地址打开面板）</span>}
    </label>
  )
}
