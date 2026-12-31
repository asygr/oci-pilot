import { createContext, ReactNode, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import { AccountSummary, api, FleetInstance, FleetOverviewResp, freshly, HealthReport } from '../api'
import { errMsg, usePersistent } from '../lib/hooks'
import { useToast } from '../ui/toast'

export type Theme = 'light' | 'dark'
export type ThemePref = Theme | 'system'

interface AppState {
  accounts: AccountSummary[]
  accountsLoaded: boolean
  reloadAccounts: () => Promise<void>
  accountName: (id: string) => string

  /** 'ALL', 'GROUP:<name>', or an account id — the console-wide scope. */
  scope: string
  setScope: (id: string) => void
  scopedIds: string[]
  groups: { name: string; count: number }[]
  /** 'lite' hides advanced menus (setting in 系统设置; Docker defaults to lite) */
  edition: 'full' | 'lite'
  setEdition: (e: 'full' | 'lite') => Promise<void>

  health: Record<string, HealthReport>
  mergeHealth: (reports: HealthReport[]) => void

  fleet: FleetOverviewResp | null
  fleetLoading: boolean
  fleetAt: number | null
  reloadFleet: (silent?: boolean) => Promise<void>

  /** Last instance list seen anywhere; feeds the command palette. */
  instanceCache: FleetInstance[]
  setInstanceCache: (list: FleetInstance[]) => void

  theme: Theme
  themePref: ThemePref
  setTheme: (t: ThemePref) => void
}

const Ctx = createContext<AppState | null>(null)

export function useApp() {
  const v = useContext(Ctx)
  if (!v) throw new Error('useApp outside provider')
  return v
}

/** The accounts' quota audit, loaded when a page that shows it opens first. */
export function useFleet(needed = true) {
  const { fleet, fleetLoading, fleetAt, accounts, reloadFleet } = useApp()
  const load = needed && !fleet && !fleetLoading && !fleetAt && accounts.length > 0
  const tried = useRef(false)
  useEffect(() => {
    if (!load || tried.current) return
    tried.current = true
    reloadFleet(true)
  }, [load, reloadFleet])
  return fleet
}

export function AppProvider({ children }: { children: ReactNode }) {
  const toast = useToast()
  const [accounts, setAccounts] = useState<AccountSummary[]>([])
  const [accountsLoaded, setAccountsLoaded] = useState(false)
  const [scope, setScopeRaw] = usePersistent<string>('oci-pilot-scope', 'ALL')
  const [health, setHealth] = useState<Record<string, HealthReport>>({})
  const [fleet, setFleet] = useState<FleetOverviewResp | null>(null)
  const [fleetLoading, setFleetLoading] = useState(false)
  const [fleetAt, setFleetAt] = useState<number | null>(null)
  const [instanceCache, setInstanceCache] = useState<FleetInstance[]>([])
  const fleetReq = useRef<Promise<void> | null>(null)
  const fleetReqSilent = useRef(true)

  const readThemePref = (): ThemePref => {
    try {
      const saved = localStorage.getItem('oci-pilot-theme')
      if (saved === 'light' || saved === 'dark') return saved
    } catch {
      /* ignore */
    }
    return 'system'
  }
  const [themePref, setThemePref] = useState<ThemePref>(readThemePref)
  const [theme, setThemeRaw] = useState<Theme>(() => (document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light'))

  const applyTheme = useCallback((resolved: Theme) => {
    const root = document.documentElement
    root.classList.add('theme-anim')
    root.dataset.theme = resolved
    document.querySelector('meta[name="theme-color"]')?.setAttribute('content', resolved === 'dark' ? '#15181e' : '#ffffff')
    window.setTimeout(() => root.classList.remove('theme-anim'), 260)
    setThemeRaw(resolved)
  }, [])

  const setTheme = useCallback(
    (pref: ThemePref) => {
      try {
        if (pref === 'system') localStorage.removeItem('oci-pilot-theme')
        else localStorage.setItem('oci-pilot-theme', pref)
      } catch {
        /* storage unavailable (e.g. private mode): ignore */
      }
      setThemePref(pref)
      const resolved: Theme = pref === 'system' ? (matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light') : pref
      applyTheme(resolved)
    },
    [applyTheme],
  )

  useEffect(() => {
    if (themePref !== 'system') return
    const mq = matchMedia('(prefers-color-scheme: dark)')
    const onChange = () => applyTheme(mq.matches ? 'dark' : 'light')
    mq.addEventListener('change', onChange)
    return () => mq.removeEventListener('change', onChange)
  }, [themePref, applyTheme])

  const reloadAccounts = useCallback(async () => {
    try {
      const list = await api.listAccounts()
      setAccounts(list)
      setScopeRaw((prev) => {
        if (prev === 'ALL') return prev
        if (prev.startsWith('GROUP:')) {
          const g = prev.slice(6)
          return list.some((a) => (a.group || '').trim() === g) ? prev : 'ALL'
        }
        return list.some((a) => a.id === prev) ? prev : 'ALL'
      })
    } catch (e) {
      toast(errMsg(e), { isErr: true })
    } finally {
      setAccountsLoaded(true)
    }
  }, [toast, setScopeRaw])

  const mergeHealth = useCallback((reports: HealthReport[]) => {
    setHealth((prev) => {
      const next = { ...prev }
      for (const r of reports) next[r.account_id] = r
      return next
    })
  }, [])

  const reloadFleet = useCallback(
    async (silent = false) => {
      // silent = what the panel keeps will do; otherwise the user asked for new figures.
      // Share one in-flight request between callers, unless a manual refresh supersedes a silent load.
      if (fleetReq.current && (silent || !fleetReqSilent.current)) return fleetReq.current
      fleetReqSilent.current = silent
      const run = (async () => {
        setFleetLoading(true)
        try {
          const res = await (silent ? api.fleetOverview() : freshly(() => api.fleetOverview()))
          setFleet(res)
          setFleetAt(Date.now())
          mergeHealth(res.accounts.map((a) => a.health))
        } catch (e) {
          if (!silent) toast(errMsg(e), { isErr: true })
        } finally {
          setFleetLoading(false)
          fleetReq.current = null
        }
      })()
      fleetReq.current = run
      return run
    },
    [mergeHealth, toast],
  )

  useEffect(() => {
    reloadAccounts()
  }, [reloadAccounts])

  const accountName = useCallback(
    (id: string) => {
      const a = accounts.find((x) => x.id === id)
      return a ? a.tenancy_name || a.name : id
    },
    [accounts],
  )

  const groups = useMemo(() => {
    const map = new Map<string, number>()
    for (const a of accounts) {
      const g = (a.group || '').trim()
      if (g) map.set(g, (map.get(g) ?? 0) + 1)
    }
    return Array.from(map.entries())
      .sort((a, b) => a[0].localeCompare(b[0]))
      .map(([name, count]) => ({ name, count }))
  }, [accounts])

  const scopedIds = useMemo(() => {
    if (scope === 'ALL') return accounts.map((a) => a.id)
    if (scope.startsWith('GROUP:')) {
      const g = scope.slice(6)
      return accounts.filter((a) => (a.group || '').trim() === g).map((a) => a.id)
    }
    return accounts.some((a) => a.id === scope) ? [scope] : []
  }, [scope, accounts])

  const [edition, setEditionState] = useState<'full' | 'lite'>('full')
  useEffect(() => {
    api
      .getSystemSettings()
      .then((s) => setEditionState(s.edition === 'lite' ? 'lite' : 'full'))
      .catch(() => {})
  }, [])
  const setEdition = useCallback(async (e: 'full' | 'lite') => {
    await api.updateSystemSettings({ edition: e })
    setEditionState(e)
  }, [])

  // A scope that points at a deleted account or an emptied group falls back to all accounts.
  useEffect(() => {
    if (accountsLoaded && scope !== 'ALL' && scopedIds.length === 0) setScopeRaw('ALL')
  }, [accountsLoaded, scope, scopedIds.length, setScopeRaw])

  const value: AppState = useMemo(
    () => ({
      accounts,
      accountsLoaded,
      reloadAccounts,
      accountName,
      scope,
      setScope: setScopeRaw,
      scopedIds,
      groups,
      edition,
      setEdition,
      health,
      mergeHealth,
      fleet,
      fleetLoading,
      fleetAt,
      reloadFleet,
      instanceCache,
      setInstanceCache,
      theme,
      themePref,
      setTheme,
    }),
    [
      accounts,
      accountsLoaded,
      reloadAccounts,
      accountName,
      scope,
      setScopeRaw,
      scopedIds,
      groups,
      edition,
      setEdition,
      health,
      mergeHealth,
      fleet,
      fleetLoading,
      fleetAt,
      reloadFleet,
      instanceCache,
      theme,
      themePref,
      setTheme,
    ],
  )

  return <Ctx.Provider value={value}>{children}</Ctx.Provider>
}
