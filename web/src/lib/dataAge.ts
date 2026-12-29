// When the Oracle data on the current page was read. The panel keeps what Oracle answered and does
// not ask again by itself, so every page says how old its figures are.
import { useSyncExternalStore } from 'react'

const seen = new Map<string, number>()
const listeners = new Set<() => void>()
let oldest: number | null = null

const settle = () => {
  const next = seen.size ? Math.min(...seen.values()) : null
  if (next === oldest) return
  oldest = next
  listeners.forEach((f) => f())
}

/** `at` = ms */
export function noteFetched(key: string, at: number) {
  seen.set(key, at)
  settle()
}

const pageOf = (h: string) => h.split('?')[0]
let page = pageOf(window.location.hash)
window.addEventListener(
  'hashchange',
  () => {
    const next = pageOf(window.location.hash)
    if (next === page) return
    page = next
    seen.clear()
    settle()
  },
  true,
)

const subscribe = (f: () => void) => {
  listeners.add(f)
  return () => void listeners.delete(f)
}
export const currentOldest = () => oldest
export const useOldest = () => useSyncExternalStore(subscribe, () => oldest)
