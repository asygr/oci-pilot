import { useCallback, useEffect, useRef, useState } from 'react'
import { freshly } from '../api'
import { currentOldest, noteFetched } from './dataAge'

export const errMsg = (e: unknown) => (e instanceof Error ? e.message : String(e))

/**
 * Fetch on mount / when deps change, from what the panel keeps. reload() = the user wants new data:
 * Oracle is asked. reload(true) = read again quietly (after an action, or following a running job):
 * kept data is fine.
 */
export function useAsync<T>(fn: () => Promise<T>, deps: unknown[]) {
  const [data, setData] = useState<T | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const seq = useRef(0)

  const load = useCallback(async (silent = false, fresh = false) => {
    const id = ++seq.current
    if (!silent) setLoading(true)
    try {
      const res = await (fresh ? freshly(fn) : fn())
      if (id === seq.current) {
        setData(res)
        setError(null)
      }
    } catch (e) {
      if (id === seq.current) setError(errMsg(e))
    } finally {
      if (id === seq.current) setLoading(false)
    }
    // Callers pass their own dependency list for `fn`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps)

  useEffect(() => {
    load()
  }, [load])
  const reload = useCallback(
    (silent = false) => load(silent, !silent),
    [load],
  )

  return { data, setData, loading, error, reload }
}

/** useState that survives reloads via localStorage. */
export function usePersistent<T>(key: string, initial: T) {
  const [value, setValue] = useState<T>(() => {
    try {
      const raw = localStorage.getItem(key)
      return raw === null ? initial : (JSON.parse(raw) as T)
    } catch {
      return initial
    }
  })
  useEffect(() => {
    try {
      localStorage.setItem(key, JSON.stringify(value))
    } catch {
    /* storage unavailable (e.g. private mode): ignore */
  }
  }, [key, value])
  return [value, setValue] as const
}

export function useInterval(fn: () => void, ms: number | null) {
  const saved = useRef(fn)
  saved.current = fn
  useEffect(() => {
    if (ms === null) return
    const tick = () => {
      if (!document.hidden) saved.current()
    }
    const id = window.setInterval(tick, ms)
    const onVisible = () => {
      if (!document.hidden) saved.current()
    }
    document.addEventListener('visibilitychange', onVisible)
    return () => {
      window.clearInterval(id)
      document.removeEventListener('visibilitychange', onVisible)
    }
  }, [ms])
}

export function useNow(ms = 1000) {
  const [now, setNow] = useState(() => Date.now())
  useInterval(() => setNow(Date.now()), ms)
  return now
}

export type FanoutError = { account_id: string; error: string }
export type FanoutResult<T> = { rows: (T & { account_id: string })[]; errors: FanoutError[] }

const fanoutCache = new Map<string, { at: number; oldest: number; rows: unknown[]; errors: FanoutError[] }>()
// Any successful write (see api.ts req) makes cached lists stale.
window.addEventListener('oci-data-changed', () => fanoutCache.clear())
export function clearFanoutCache(prefix?: string) {
  if (!prefix) {
    fanoutCache.clear()
    return
  }
  for (const k of fanoutCache.keys()) {
    if (k.startsWith(prefix)) fanoutCache.delete(k)
  }
}

function sleepAbort(ms: number, signal?: AbortSignal): Promise<void> {
  if (signal?.aborted) return Promise.resolve()
  return new Promise((resolve) => {
    const onAbort = () => {
      window.clearTimeout(timer)
      resolve()
    }
    const timer = window.setTimeout(() => {
      signal?.removeEventListener('abort', onAbort)
      resolve()
    }, ms)
    signal?.addEventListener('abort', onAbort, { once: true })
  })
}

/** Run fn for every account with limited concurrency, collecting rows and per-account errors. */
export async function fanout<T>(
  accountIds: string[],
  fn: (accountId: string) => Promise<T[]>,
  limit = 3,
  onProgress?: (state: { rows: (T & { account_id: string })[]; errors: FanoutError[]; done: number; total: number }) => void,
  signal?: AbortSignal,
): Promise<FanoutResult<T>> {
  const rows: (T & { account_id: string })[] = []
  const errors: FanoutError[] = []
  let next = 0
  let done = 0
  const total = accountIds.length
  const worker = async () => {
    while (next < accountIds.length && !signal?.aborted) {
      const i = next++
      const id = accountIds[i]
      // Spread account requests out so many tenancies don't hit the cloud API in the same instant.
      if (i > 0) await sleepAbort(150 + Math.random() * 300, signal)
      if (signal?.aborted) break
      try {
        const list = await fn(id)
        if (signal?.aborted) break
        for (const r of list) rows.push({ ...r, account_id: id })
      } catch (e) {
        if (signal?.aborted) break
        errors.push({ account_id: id, error: errMsg(e) })
      } finally {
        if (!signal?.aborted) {
          done++
          onProgress?.({ rows: rows.slice(), errors: errors.slice(), done, total })
        }
      }
    }
  }
  await Promise.all(Array.from({ length: Math.min(limit, accountIds.length) }, worker))
  return { rows, errors }
}

/**
 * Progressive multi-account fanout:
 * - Renders rows as each account finishes instead of waiting for the slowest account.
 * - Rows seen before are shown at once; beyond `ttlMs` they are read again from the panel (not Oracle).
 * - reload() asks Oracle; reload(true) only reads again what the panel keeps.
 * - Cancels remaining queued accounts on unmount or scope change.
 */
export function useFanout<T>(
  cachePrefix: string,
  accountIds: string[],
  fn: (accountId: string) => Promise<T[]>,
  deps: unknown[] = [],
  ttlMs = 30_000,
) {
  const key = `${cachePrefix}:${accountIds.join(',')}`
  const cached = fanoutCache.get(key)
  const fresh = cached && Date.now() - cached.at < ttlMs

  const [rows, setRows] = useState<(T & { account_id: string })[]>(() =>
    fresh ? (cached.rows as (T & { account_id: string })[]) : [],
  )
  const [errors, setErrors] = useState<FanoutError[]>(() => (fresh ? cached.errors : []))
  const [loading, setLoading] = useState(!fresh && accountIds.length > 0)
  const [progress, setProgress] = useState({ done: fresh ? accountIds.length : 0, total: accountIds.length })
  const seq = useRef(0)
  const ctrlRef = useRef<AbortController | null>(null)
  const fnRef = useRef(fn)
  fnRef.current = fn
  // Per-account overrides completed via retryAccount while a full fanout may still be running.
  const retriedRef = useRef<Map<string, { rows: (T & { account_id: string })[]; error?: string }>>(new Map())

  const applyOverrides = useCallback(
    (baseRows: (T & { account_id: string })[], baseErrors: FanoutError[]) => {
      if (retriedRef.current.size === 0) return { rows: baseRows, errors: baseErrors }
      const ids = retriedRef.current
      const rows = [...baseRows.filter((r) => !ids.has(r.account_id))]
      const errors = [...baseErrors.filter((e) => !ids.has(e.account_id))]
      for (const [accId, ov] of ids) {
        rows.push(...ov.rows)
        if (ov.error) errors.push({ account_id: accId, error: ov.error })
      }
      return { rows, errors }
    },
    [],
  )

  const run = useCallback(
    async (force = false, fresh = false) => {
      ctrlRef.current?.abort()
      const ctrl = new AbortController()
      ctrlRef.current = ctrl
      retriedRef.current = new Map()
      const id = ++seq.current
      if (accountIds.length === 0) {
        setRows([])
        setErrors([])
        setProgress({ done: 0, total: 0 })
        setLoading(false)
        return
      }
      const hit = !force ? fanoutCache.get(key) : undefined
      if (hit && Date.now() - hit.at < ttlMs) {
        noteFetched(key, hit.oldest)
        setRows(hit.rows as (T & { account_id: string })[])
        setErrors(hit.errors)
        setProgress({ done: accountIds.length, total: accountIds.length })
        setLoading(false)
        return
      }
      setLoading(true)
      setProgress({ done: 0, total: accountIds.length })
      if (!hit) {
        setRows([])
        setErrors([])
      }
      const res = await fanout(
        accountIds,
        fresh ? (a) => freshly(() => fnRef.current(a)) : (a) => fnRef.current(a),
        3,
        (p) => {
          if (id !== seq.current || ctrl.signal.aborted) return
          const merged = applyOverrides(p.rows, p.errors)
          setRows(merged.rows)
          setErrors(merged.errors)
          setProgress({ done: p.done, total: p.total })
        },
        ctrl.signal,
      )
      if (id === seq.current && !ctrl.signal.aborted) {
        const merged = applyOverrides(res.rows, res.errors)
        fanoutCache.set(key, { at: Date.now(), oldest: currentOldest() ?? Date.now(), rows: merged.rows, errors: merged.errors })
        setRows(merged.rows)
        setErrors(merged.errors)
        setProgress({ done: accountIds.length, total: accountIds.length })
        setLoading(false)
      }
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [key, ttlMs, ...deps],
  )

  useEffect(() => {
    run(false)
    return () => {
      ctrlRef.current?.abort()
    }
  }, [run])

  const reload = useCallback(
    (silent?: boolean) => run(true, silent !== true),
    [run],
  )

  /** Retry only one failed account without re-querying healthy ones. */
  const retryAccount = useCallback(
    async (accountId: string) => {
      const id = seq.current
      try {
        const list = await freshly(() => fnRef.current(accountId))
        if (id !== seq.current) return
        const nextRows = list.map((r) => ({ ...r, account_id: accountId }))
        retriedRef.current.set(accountId, { rows: nextRows })
        setRows((prev) => {
          const merged = [...prev.filter((r) => r.account_id !== accountId), ...nextRows]
          const existing = fanoutCache.get(key)
          if (existing) existing.rows = merged
          return merged
        })
        setErrors((prev) => {
          const next = prev.filter((e) => e.account_id !== accountId)
          const existing = fanoutCache.get(key)
          if (existing) existing.errors = next
          return next
        })
      } catch (e) {
        if (id !== seq.current) return
        const msg = errMsg(e)
        retriedRef.current.set(accountId, { rows: [], error: msg })
        setErrors((prev) => {
          const next = [...prev.filter((x) => x.account_id !== accountId), { account_id: accountId, error: msg }]
          const existing = fanoutCache.get(key)
          if (existing) existing.errors = next
          return next
        })
      }
    },
    [key],
  )

  return { data: { rows, errors }, rows, errors, loading, progress, reload, retryAccount }
}

export function copyText(text: string) {
  if (navigator.clipboard?.writeText) return navigator.clipboard.writeText(text)
  const ta = document.createElement('textarea')
  ta.value = text
  document.body.appendChild(ta)
  ta.select()
  document.execCommand('copy')
  ta.remove()
  return Promise.resolve()
}

export function downloadFile(name: string, content: string, type = 'text/plain') {
  const url = URL.createObjectURL(new Blob([content], { type }))
  const a = document.createElement('a')
  a.href = url
  a.download = name
  a.click()
  URL.revokeObjectURL(url)
}

/** The value if it is an array, else []: tolerates an API (or preview mock) answering with something else. */
export const asArray = <T,>(v: T[] | null | undefined): T[] => (Array.isArray(v) ? v : [])
