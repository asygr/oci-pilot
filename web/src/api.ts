import { noteFetched } from './lib/dataAge'
export interface AccountSummary {
  id: string
  name: string
  tenancy_name?: string | null
  user_email?: string | null
  user: string
  fingerprint: string
  tenancy: string
  region: string
  compartment_id?: string | null
  has_private_key: boolean
  default_ssh_pub_key?: string | null
  proxy?: string | null
  subscribed_regions: string[]
  home_region?: string | null
  account_type?: 'FREE' | 'TRIAL' | 'PAYG' | 'PAID' | 'UNKNOWN' | null
  note?: string | null
  group?: string | null
  created_at?: string | null
  trial_days_left?: number | null
  trial_ends_at?: string | null
  use_agent_proxy?: boolean
  agent_online_ip?: string | null
  /** machine chosen as the exit (instance OCID or node id); empty = any online one */
  exit_via?: string | null
  /** machine in use now; fallback = not the chosen one, which is offline */
  exit_name?: string | null
  exit_fallback?: boolean
  /** How the latest API request left the panel; note = why the agent was skipped. */
  egress?: { via: 'agent' | 'proxy' | 'direct'; at: string; note?: string } | null
}

export interface AgentMetrics {
  hostname: string
  os: string
  arch: string
  public_ip?: string | null
  cpu_pct: number
  mem_used_mb: number
  mem_total_mb: number
  disk_used_gb: number
  disk_total_gb: number
  net_rx_bytes: number
  net_tx_bytes: number
  uptime_sec: number
  version: string
  instance_id?: string | null
  exec_off?: boolean
}

export interface AgentView {
  id: string
  name: string
  account_id?: string | null
  account_name?: string | null
  created_at: string
  online: boolean
  last_seen_at?: string | null
  metrics?: AgentMetrics | null
  instance_id?: string | null
  /** older than the panel */
  outdated?: boolean
}

/** One entry of 「需要处理」. */
export interface Todo {
  id: string
  level: 'bad' | 'warn' | 'info'
  title: string
  detail: string
  action: string
  link: string
}

/** One entry of the notification centre. */
export interface Notice {
  id: string
  at: string
  level: 'info' | 'good' | 'warn' | 'bad'
  title: string
  body: string
  link?: string | null
  read: boolean
  failed: string[]
  pushed: boolean
}

export interface AgentExecResult {
  exit_code: number
  stdout: string
  stderr: string
  duration_ms: number
  error?: string | null
}

export interface HealthRecord {
  at: string
  status: string
  http_status: number
  latency_ms: number
  message: string
}

export interface AccountHealthHistory {
  consecutive_failures: number
  last_ok_at?: string | null
  first_fail_at?: string | null
  records: HealthRecord[]
}

export interface ServiceCost {
  service: string
  cost: number
  currency: string
}

export interface UsageSummary {
  month: string
  total_cost: number
  currency: string
  items: ServiceCost[]
}

export interface FleetUsageItem extends UsageSummary {
  account_id: string
  account_name: string
  account_type?: string | null
  error?: string | null
}

export interface CacheStats {
  entries: number
  hits: number
  misses: number
  disk_path: string
}

export interface RegionSubscription {
  region: string
  is_home: boolean
  status: string
}

export interface LimitRow {
  label?: string | null
  service: string
  name: string
  scope: string
  availability_domain?: string | null
  limit: number
  used?: number | null
  available?: number | null
}

export interface AuditLog {
  events: AuditEvent[]
  since: string
  complete: boolean
}

export interface AuditEvent {
  time: string
  event_name: string
  source: string
  action: string
  principal: string
  ip: string
  user_agent: string
  resource: string
  status: string
  region: string
}

export interface PublicIpInfo {
  id: string
  ip_address: string
  display_name: string
  lifetime: string
  lifecycle_state: string
  private_ip_id?: string | null
  assigned_instance_id?: string | null
  assigned_instance_name?: string | null
  region: string
  time_created: string
}

export interface TaskView {
  id: string
  kind: 'IP_HUNT' | 'RESCUE' | 'RESCUE_EXIT' | 'RESCUE_KEY' | 'AGENT_INSTALL' | 'REINSTALL' | 'REIMAGE' | 'ONBOARD'
  title: string
  account_id: string
  account_name: string
  region: string
  status: 'RUNNING' | 'SUCCEEDED' | 'FAILED' | 'STOPPED'
  attempts: number
  started_at: string
  finished_at?: string | null
  next_run_at?: string | null
  last_error?: string | null
  result: { ip?: string; hit?: string | null; boot_volume_id?: string; attachment_id?: string; helper_id?: string; helper_name?: string; done?: boolean; restored?: boolean; user?: string | null; old_volume_id?: string; new_volume_id?: string } | null
  params: {
    instance_id: string
    instance_name: string
    cidrs?: string[]
    max_attempts?: number
    interval_sec?: number
    mode?: 'enter' | 'exit'
    helper_id?: string
    helper_name?: string
    /** AGENT_INSTALL / REINSTALL */
    ip?: string
    os?: string
    ssh_port?: number
    key_name?: string
    key_generated?: boolean
    /** REIMAGE */
    source?: 'image' | 'backup' | 'volume'
    source_name?: string
    install_agent?: boolean
    server_url?: string | null
    /** ONBOARD: panel address for the agent, when one is wanted */
    server?: string | null
  }
  logs: string[]
}

export interface GrabSpec {
  shape: string
  ocpus: number
  memory_in_gbs: number
}

export interface SecuritySettings {
  totp_enabled: boolean
  has_password: boolean
  master_key_fingerprint: string
  master_key_from_env: boolean
  encrypted_accounts: number
  tokens: {
    id: string
    name: string
    prefix: string
    kind: 'session' | 'api'
    created_at: string
    last_used_at?: string | null
    expires_at?: string | null
    /** the session this browser is using */
    current?: boolean
  }[]
  session_idle_days?: number
  session_max_days?: number
  login_max_fails?: number
  login_lock_minutes?: number
}

export interface ReleaseInfo {
  version: string
  tag: string
  url: string
  notes: string
  published_at: string
}

export interface UpdateHelper {
  helper_version: number
  installed_at: string
  last_run: string
  /** installed | running | upgraded | up_to_date | rolled_back | failed */
  last_result: string
  message: string
  auto: boolean
  pending: boolean
  /** docker = host helper from install.sh; self = the panel upgrades its own program (binary installs) */
  kind?: 'docker' | 'self'
  /** self: version kept for one-click rollback */
  prev_version?: string | null
  /** self: package name for this machine, and whether the latest release has it */
  package?: string | null
  package_ready?: boolean
}

export interface UpdateInfo {
  current: string
  build: string
  deploy: 'docker' | 'binary'
  repo: string
  checks_disabled: boolean
  latest: ReleaseInfo | null
  update_available: boolean
  checked_at: string | null
  check_error: string | null
  helper: UpdateHelper | null
  /** binary installs that cannot upgrade themselves: why */
  self_unsupported?: string | null
  releases_url?: string
}

export interface LocalBackup {
  name: string
  created_at: string
  files: string[]
  bytes: number
}

export interface SystemSettings {
  /** lite = fewer menus for individual users; full = everything */
  edition?: 'full' | 'lite'
  has_panel_password: boolean
  password_from_env: boolean
  watch: { alert_agent_offline: boolean }
  public_url?: string | null
  token?: string | null
}

export interface BackupEnvelope {
  format: string
  version: number
  created_at: string
  kdf: string
  iterations: number
  salt: string
  data: string
}

export interface HealthReport {
  account_id: string
  account_name: string
  region: string
  status: 'ALIVE' | 'AUTH_FAILED' | 'RATE_LIMITED' | 'ERROR'
  http_status: number
  latency_ms: number
  availability_domains: string[]
  message: string
}

export interface ShapeInfo {
  shape: string
  billing: 'ALWAYS_FREE' | 'LIMITED_FREE' | 'PAID' | string
  processor: string
  flex: boolean
  max_ocpus: number
  max_memory_gb: number
  memory_per_ocpu: number
}

export interface FreeTierAudit {
  arm_ocpus_used: number
  arm_ocpus_limit: number
  arm_memory_gb_used: number
  arm_memory_gb_limit: number
  amd_micro_used: number
  amd_micro_limit: number
  boot_volume_gb_used: number
  boot_volume_gb_limit: number
  block_volume_gb_used?: number
  free_backups_limit?: number
  orphaned_volumes_count: number
  total_instances: number
  running_instances: number
  billing_risks?: string[]
  other_compartments?: string[]
}

export interface InstanceInfo {
  id: string
  display_name: string
  lifecycle_state: string
  shape: string
  ocpus: number
  memory_in_gbs: number
  availability_domain: string
  region: string
  time_created: string
  public_ip?: string | null
  private_ip?: string | null
  ipv6?: string | null
  vnic_id?: string | null
  ssh_authorized_keys?: string | null
}

export interface ProxyPool {
  items: { proxy: string; accounts: number }[]
  accounts_without_proxy: number
}

export interface SshKeyInfo {
  id: string
  name: string
  public_key: string
  fingerprint: string
  algorithm: string
  has_private_key: boolean
  is_default: boolean
  source: 'generated' | 'imported'
  created_at: string
  /** accounts whose own default is this key */
  account_ids: string[]
}

/** Key a launch ended up using. */
export interface UsedSshKey {
  id?: string | null
  name: string
  generated: boolean
}

export interface ApiKeyInfo {
  key_id: string
  fingerprint: string
  time_created: string
  lifecycle_state: string
  is_current: boolean
}

export interface ImageInfo {
  id: string
  display_name: string
  operating_system: string
  operating_system_version: string
}

export interface SecurityListInfo {
  region: string
  id: string
  display_name: string
  vcn_id: string
  ingress_count: number
  egress_count: number
  ingress_rules: Record<string, unknown>[]
  egress_rules: Record<string, unknown>[]
}

export interface BootVolumeInfo {
  region: string
  id: string
  display_name: string
  availability_domain: string
  size_in_gbs: number
  vpus_per_gb: number
  lifecycle_state: string
  is_orphaned: boolean
  time_created: string
}

export interface GrabJobView {
  id: string
  account_id: string
  account_name: string
  region: string
  display_name: string
  shape: string
  ocpus: number
  memory_in_gbs: number
  boot_volume_gb: number
  interval_sec: number
  status: 'RUNNING' | 'QUEUED' | 'SUCCEEDED' | 'STOPPED' | 'FAILED'
  attempts: number
  started_at: string
  next_retry_at?: string | null
  last_error?: string | null
  created_instance_id?: string | null
  public_ip?: string | null
  logs: string[]
  request?: (GrabPayload & { account_id: string }) | null
  fallback_count?: number
  rate_limited_count?: number
  mode?: GrabMode
  /** resize mode: 'launch' while the seed instance is being grabbed, then 'resize' */
  phase?: 'launch' | 'resize' | null
  target_ocpus?: number | null
  target_memory_in_gbs?: number | null
  depends_on_job_id?: string | null
  depends_on_name?: string | null
}

/** launch = create the spec directly; resize = 升降配抢机 (small instance, then resize to the target) */
export type GrabMode = 'launch' | 'resize'

export interface GrabPayload {
  display_name: string
  shape: string
  ocpus: number
  memory_in_gbs: number
  boot_volume_gb: number
  interval_sec: number
  jitter_sec?: number
  os_filter?: string
  ssh_public_key?: string
  /** library key id, or "auto" to generate a new pair */
  ssh_key_id?: string
  cloud_init_script?: string
  region?: string
  availability_domains?: string[]
  fallback?: GrabSpec[]
  post_open_ports?: boolean
  post_enable_ipv6?: boolean
  mode?: GrabMode
  /** resize mode: upgrade this existing instance instead of launching a seed */
  resize_instance_id?: string
  target_ocpus?: number
  target_memory_in_gbs?: number
  /** resize mode: climb one OCPU at a time */
  resize_step?: boolean
  /** wait for this job to SUCCEED before starting */
  depends_on_job_id?: string
  image_id?: string
  subnet_id?: string
  boot_volume_vpus_per_gb?: number
  assign_public_ip?: boolean
  install_agent?: boolean
  server_url?: string
}

export interface NotifyConfig {
  telegram_bot_token: string
  telegram_chat_id: string
  webhook_url: string
  bark_url: string
  serverchan_key: string
  pushplus_token: string
  dingtalk_webhook: string
  feishu_webhook: string
  wecom_webhook: string
  smtp_host: string
  smtp_port: number
  smtp_security: string
  smtp_user: string
  smtp_password: string
  smtp_from: string
  smtp_to: string
  telegram_commands: boolean
}

export interface FleetAccountItem {
  account: AccountSummary
  health: HealthReport
  audit?: FreeTierAudit | null
}

export interface FleetSummary {
  total_accounts: number
  alive_accounts: number
  total_instances: number
  running_instances: number
  arm_ocpus_free: number
  arm_memory_gb_free: number
  orphaned_volumes: number
  active_grab_jobs: number
  active_tasks?: number
}

export interface FleetOverviewResp {
  summary: FleetSummary
  accounts: FleetAccountItem[]
}

export interface FleetInstance extends InstanceInfo {
  account_id: string
  account_name: string
  tenancy_name?: string | null
  user_email?: string | null
}

export interface AiAccess {
  tokens: { id: string; name: string; can_act: boolean; free_exec: boolean; created_at: string; last_used_at?: string | null }[]
  log: {
    id: string
    at: string
    by: string
    tool: string
    title: string
    /** Not empty: it had to wait for the user. */
    reasons: string[]
    status: 'waiting' | 'running' | 'done' | 'failed' | 'rejected' | 'expired'
    finished_at?: string | null
    error?: string | null
    command?: string | null
    output?: string | null
  }[]
  valid_min: number
}

export function getPilotToken(): string {
  try {
    return localStorage.getItem('oci-pilot-token') || ''
  } catch {
    return ''
  }
}

export function setPilotToken(token: string) {
  try {
    if (token) localStorage.setItem('oci-pilot-token', token)
    else localStorage.removeItem('oci-pilot-token')
  } catch {
    /* storage unavailable (e.g. private mode): ignore */
  }
}

let fresh = false
let lastWrite = 0
/**
 * Run `fn` for a press on 刷新 / 重试: the requests it starts at once go to Oracle instead of being
 * answered from what the panel keeps. Right after a change that is not needed: the panel has just
 * dropped what the change touched, and only that is read again.
 */
export function freshly<T>(fn: () => T): T {
  const before = fresh
  fresh = Date.now() - lastWrite > 2500
  try {
    return fn()
  } finally {
    fresh = before
  }
}

export async function req<T>(path: string, init?: RequestInit): Promise<T> {
  const token = getPilotToken()
  const method = (init?.method ?? 'GET').toUpperCase()
  const key = path
  if (method === 'GET' && fresh) {
    path += `${path.includes('?') ? '&' : '?'}refresh=1`
  }
  const res = await fetch(`/api${path}`, {
    headers: {
      'Content-Type': 'application/json',
      ...(token ? { 'X-Pilot-Token': token } : {}),
      ...(init?.headers || {}),
    },
    ...init,
  })
  const data = await res.json().catch(() => ({}))
  const at = Number(res.headers.get('x-fetched-at'))
  if (at) noteFetched(key, at * 1000)
  if (res.status === 401 && !path.startsWith('/auth/')) {
    window.dispatchEvent(new CustomEvent('oci-auth-required'))
  }
  if (!res.ok) {
    const msg = String(data?.error || `HTTP ${res.status}`)
    // Oracle's own wording says nothing about what to do.
    if (msg.includes('NotAuthenticated')) throw new Error('Oracle 拒绝了这个账号的密钥（HTTP 401）。先登录 Oracle 控制台确认账号没有被停用，能登录再到「编辑」里更换密钥')
    throw new Error(msg)
  }
  if (method !== 'GET' && !path.startsWith('/auth/')) {
    // A write changed something: client list caches are stale.
    if (path.startsWith('/accounts/')) lastWrite = Date.now()
    window.dispatchEvent(new Event('oci-data-changed'))
  }
  return data as T
}

export const rq = (region?: string) => (region ? `region=${encodeURIComponent(region)}` : '')
export const withQ = (path: string, ...parts: string[]) => {
  const q = parts.filter(Boolean).join('&')
  return q ? `${path}${path.includes('?') ? '&' : '?'}${q}` : path
}
export const post = (body?: unknown): RequestInit => ({ method: 'POST', body: JSON.stringify(body ?? {}) })
export const put = (body: unknown): RequestInit => ({ method: 'PUT', body: JSON.stringify(body) })
export const enc = encodeURIComponent

export interface CreateInstancePayload {
  display_name: string
  availability_domain: string
  shape: string
  ocpus?: number
  memory_in_gbs?: number
  image_id: string
  subnet_id?: string
  boot_volume_gb: number
  boot_volume_vpus_per_gb?: number
  ssh_public_key?: string
  /** library key id, or "auto" to generate a new pair */
  ssh_key_id?: string
  cloud_init_script?: string
  assign_public_ip?: boolean
  install_agent?: boolean
  server_url?: string
}

export const api = {
  // accounts
  listAccounts: () => req<AccountSummary[]>('/accounts'),
  addAccount: (payload: { name?: string; ini_config: string; private_key_pem: string; default_ssh_pub_key?: string; proxy?: string }) =>
    req<AccountSummary & { updated?: boolean }>('/accounts', post(payload)),
  quickImportCreate: (origin: string) => req<{ token: string; expires_in: number; command: string }>('/accounts/quick-import', post({ origin })),
  quickImportStatus: (token: string) =>
    req<{ status: 'pending' | 'importing' | 'done' | 'failed' | 'expired'; error?: string | null; source?: string | null; attempts?: number; account?: AccountSummary | null; expires_in?: number }>(
      `/accounts/quick-import/${token}`,
    ),
  quickImportCancel: (token: string) => req<{ ok: boolean }>(`/accounts/quick-import/${token}`, { method: 'DELETE' }),
  batchAddAccounts: (items: { name?: string; ini_config: string; private_key_pem: string; default_ssh_pub_key?: string; proxy?: string }[]) =>
    req<{ added: AccountSummary[]; failed: { index: number; name: string; error: string }[] }>('/accounts/batch', post({ items })),
  updateAccount: (id: string, patch: { name?: string; default_ssh_pub_key?: string; proxy?: string; compartment_id?: string; note?: string; group?: string; use_agent_proxy?: boolean; exit_via?: string; proxy_from_pool?: boolean; ini_config?: string; private_key_pem?: string }) =>
    req<{ account: AccountSummary; health?: HealthReport | null; rekeyed?: boolean; resumed_jobs?: number }>(`/accounts/${id}`, { method: 'PATCH', body: JSON.stringify(patch) }),
  syncAccount: (id: string) => req<AccountSummary>(`/accounts/${id}/sync`, post()),
  deleteAccount: (id: string) => req(`/accounts/${id}`, { method: 'DELETE' }),
  accountRegions: (id: string) => req<RegionSubscription[]>(`/accounts/${id}/regions`),
  listApiKeys: (id: string) => req<ApiKeyInfo[]>(`/accounts/${id}/api-keys`),
  deleteApiKey: (id: string, fp: string) => req(`/accounts/${id}/api-keys/${enc(fp)}`, { method: 'DELETE' }),

  // ssh keys
  listSshKeys: () => req<SshKeyInfo[]>('/ssh-keys'),
  createSshKey: (payload: { name: string; public_key?: string; private_key?: string; set_default?: boolean }) => req<SshKeyInfo>('/ssh-keys', post(payload)),
  renameSshKey: (id: string, name: string) => req(`/ssh-keys/${id}`, { method: 'PATCH', body: JSON.stringify({ name }) }),
  setDefaultSshKey: (id: string | null) => req('/ssh-keys/default', put({ id })),
  deleteSshKey: (id: string) => req(`/ssh-keys/${id}`, { method: 'DELETE' }),
  exportSshKey: (id: string) => req<{ filename: string; private_key: string; public_key: string }>(`/ssh-keys/${id}/export`),

  healthOne: (id: string) => req<HealthReport>(`/accounts/${id}/health`),
  healthHistory: (id: string) => req<AccountHealthHistory>(`/accounts/${id}/health-history`),
  audit: (id: string) => req<FreeTierAudit>(`/accounts/${id}/audit`),
  accountUsage: (id: string) => req<UsageSummary>(`/accounts/${id}/usage`),
  fleetUsage: (accountId?: string) => req<FleetUsageItem[]>(withQ('/fleet/usage', accountId ? `account_id=${enc(accountId)}` : '')),
  cacheStats: () => req<CacheStats>('/cache/stats'),
  cacheClear: () => req<{ ok: boolean }>('/cache/clear', post()),
  // agents
  listAgents: () => req<AgentView[]>('/agents'),
  createAgent: (p: { name: string; account_id?: string; server_url?: string; allow_exec?: boolean; instance_id?: string }) =>
    req<{ id: string; name: string; account_id?: string | null; token: string; run_cmd: string; install_cmd: string; cloud_init: string }>('/agents', post(p)),
  deleteAgent: (id: string) => req<{ uninstalled?: boolean }>(`/agents/${id}`, { method: 'DELETE' }),
  updateAgent: (id: string) => req(`/agents/${id}/update`, post()),
  execAgent: (id: string, command: string, timeout_sec = 30) => req<AgentExecResult>(`/agents/${id}/exec`, post({ command, timeout_sec })),

  // governance
  limits: (id: string, region?: string, service?: string) =>
    req<LimitRow[]>(withQ(`/accounts/${id}/limits`, rq(region), service ? `service=${enc(service)}` : '')),
  limitServices: (id: string, region?: string) => req<{ name: string; description: string }[]>(withQ(`/accounts/${id}/limit-services`, rq(region))),
  limitUsage: (id: string, service: string, name: string, region?: string, ad?: string | null) =>
    req<{ used: number; available: number }>(
      withQ(`/accounts/${id}/limits/usage`, rq(region), `service=${enc(service)}`, `name=${enc(name)}`, ad ? `ad=${enc(ad)}` : ''),
    ),
  auditEvents: (id: string, hours: number, region?: string, reads = false) =>
    req<AuditLog>(withQ(`/accounts/${id}/audit-events`, rq(region), `hours=${hours}`, reads ? 'reads=true' : '')),

  // compute
  listInstances: (id: string, region?: string) => req<InstanceInfo[]>(withQ(`/accounts/${id}/instances`, rq(region))),
  createInstance: (id: string, region: string, payload: CreateInstancePayload) =>
    req<{ id: string; displayName: string; ssh_key?: UsedSshKey }>(withQ(`/accounts/${id}/instances`, rq(region)), post(payload)),
  listAds: (id: string, region?: string) => req<string[]>(withQ(`/accounts/${id}/availability-domains`, rq(region))),
  listShapes: (id: string, region?: string) => req<ShapeInfo[]>(withQ(`/accounts/${id}/shapes`, rq(region))),
  listOs: (id: string, shape: string, region?: string) =>
    req<string[]>(withQ(`/accounts/${id}/operating-systems`, `shape=${enc(shape)}`, rq(region))),
  listImages: (id: string, shape: string, region?: string, os?: string) =>
    req<ImageInfo[]>(withQ(`/accounts/${id}/images`, `shape=${enc(shape)}`, rq(region), os ? `os=${enc(os)}` : '')),
  instanceAction: (id: string, instId: string, action: string, region?: string) =>
    req(withQ(`/accounts/${id}/instances/${instId}/action`, rq(region)), post({ action })),
  resizeInstance: (id: string, instId: string, ocpus: number, memory_in_gbs: number, region?: string) =>
    req(withQ(`/accounts/${id}/instances/${instId}/resize`, rq(region)), put({ ocpus, memory_in_gbs })),
  changeIp: (id: string, instId: string, region?: string) =>
    req<{ old_ip?: string; new_ip: string; tcp_reachable: boolean; tcp_latency_ms?: number | null }>(
      withQ(`/accounts/${id}/instances/${instId}/change-ip`, rq(region)),
      post(),
    ),
  enableIpv6: (id: string, instId: string, region?: string) =>
    req<{ ipv6: string; alreadyEnabled: boolean }>(withQ(`/accounts/${id}/instances/${instId}/enable-ipv6`, rq(region)), post()),
  createConsole: (id: string, instId: string, ssh_public_key: string, region?: string) =>
    req<{ connectionString?: string; vncConnectionString?: string }>(withQ(`/accounts/${id}/instances/${instId}/console`, rq(region)), post({ ssh_public_key })),
  terminateInstance: (id: string, instId: string, preserveBootVolume = false, region?: string) =>
    req<{ cleaned?: string[] }>(withQ(`/accounts/${id}/instances/${instId}`, `preserve_boot_volume=${preserveBootVolume}`, rq(region)), { method: 'DELETE' }),

  // network
  listSubnets: (id: string, region?: string) =>
    req<{ id: string; display_name: string; cidr_block: string; prohibit_public_ip: boolean }[]>(withQ(`/accounts/${id}/subnets`, rq(region))),
  listSecurityLists: (id: string, region?: string) => req<SecurityListInfo[]>(withQ(`/accounts/${id}/security-lists`, rq(region))),
  openAllPorts: (id: string, slId: string, region?: string, ipv6 = false) =>
    req(withQ(`/accounts/${id}/security-lists/${slId}/open-all`, rq(region)), post({ ipv6 })),
  addPortRule: (id: string, slId: string, payload: { protocol: string; port_min: number; port_max: number; cidr?: string; description?: string }, region?: string) =>
    req(withQ(`/accounts/${id}/security-lists/${slId}/add-port`, rq(region)), post(payload)),
  replaceRules: (id: string, slId: string, ingress: Record<string, unknown>[], egress: Record<string, unknown>[], region?: string) =>
    req(withQ(`/accounts/${id}/security-lists/${slId}/rules`, rq(region)), put({ ingress, egress })),
  initNetwork: (id: string, region?: string) => req(withQ(`/accounts/${id}/network/init`, rq(region)), post()),
  listPublicIps: (id: string, region?: string) => req<PublicIpInfo[]>(withQ(`/accounts/${id}/public-ips`, rq(region))),
  createPublicIp: (id: string, region: string, display_name?: string, instance_id?: string) =>
    req<{ id: string; ipAddress: string }>(withQ(`/accounts/${id}/public-ips`, rq(region)), post({ display_name, instance_id })),
  deletePublicIp: (id: string, ipId: string, region?: string) => req(withQ(`/accounts/${id}/public-ips/${ipId}`, rq(region)), { method: 'DELETE' }),
  assignPublicIp: (id: string, ipId: string, instance_id: string, region?: string) =>
    req(withQ(`/accounts/${id}/public-ips/${ipId}/assign`, rq(region)), post({ instance_id })),
  unassignPublicIp: (id: string, ipId: string, give_ephemeral: boolean, region?: string) =>
    req(withQ(`/accounts/${id}/public-ips/${ipId}/unassign`, rq(region)), post({ give_ephemeral })),

  // storage
  listBootVolumes: (id: string, region?: string) => req<BootVolumeInfo[]>(withQ(`/accounts/${id}/boot-volumes`, rq(region))),
  resizeBootVolume: (id: string, bvId: string, size_in_gbs: number, region?: string) =>
    req(withQ(`/accounts/${id}/boot-volumes/${bvId}/resize`, rq(region)), put({ size_in_gbs })),
  deleteBootVolume: (id: string, bvId: string, region?: string) => req(withQ(`/accounts/${id}/boot-volumes/${bvId}`, rq(region)), { method: 'DELETE' }),
  backupBootVolume: (id: string, bvId: string, region?: string) => req(withQ(`/accounts/${id}/boot-volumes/${bvId}/backup`, rq(region)), post({})),

  // grabber & tasks
  listGrabJobs: () => req<GrabJobView[]>('/grabber/jobs'),
  startGrabJob: (payload: GrabPayload & { account_id: string }) => req<GrabJobView>('/grabber/jobs', post(payload)),
  stopGrabJob: (jobId: string) => req(`/grabber/jobs/${jobId}/stop`, post()),
  rerunGrabJob: (jobId: string) => req<GrabJobView>(`/grabber/jobs/${jobId}/rerun`, post()),
  deleteGrabJob: (jobId: string) => req(`/grabber/jobs/${jobId}`, { method: 'DELETE' }),
  listTasks: () => req<TaskView[]>('/tasks'),
  startIpHunt: (payload: { account_id: string; region?: string; instance_id: string; instance_name: string; cidrs: string[]; max_attempts: number; interval_sec: number }) =>
    req<TaskView>('/tasks/ip-hunt', post(payload)),
  stopTask: (id: string) => req(`/tasks/${id}/stop`, post()),
  deleteTask: (id: string) => req(`/tasks/${id}`, { method: 'DELETE' }),

  // what needs attention, and what happened
  todo: () => req<{ items: Todo[] }>('/todo'),
  listNotices: () => req<{ items: Notice[]; unread: number }>('/notices'),
  readNotices: (ids: string[] = []) => req('/notices/read', post({ ids })),
  clearNotices: () => req('/notices', { method: 'DELETE' }),

  // settings & auth
  authStatus: () => req<{ locked: boolean; totp: boolean; needs_setup?: boolean }>('/auth/status'),
  authSetup: (password: string) => req<{ ok: boolean; token: string }>('/auth/setup', post({ password })),
  revokeOtherSessions: () => req<{ removed: number }>('/settings/security/sessions/revoke-others', post()),
  listBackups: () => req<{ dir: string; keep: number; items: LocalBackup[] }>('/settings/backups'),
  runBackup: () => req<LocalBackup>('/settings/backups', post()),
  getUpdate: () => req<UpdateInfo>('/system/update'),
  checkUpdate: () => req<UpdateInfo>('/system/update/check', post()),
  applyUpdate: () => req<UpdateInfo>('/system/update/apply', post()),
  setAutoUpdate: (auto: boolean) => req<UpdateInfo>('/system/update/auto', put({ auto })),
  rollbackUpdate: () => req<UpdateInfo>('/system/update/rollback', post()),
  authLogin: (password: string, code?: string) => req<{ ok: boolean; token: string }>('/auth/login', post({ password, code })),
  authLogout: () => req('/auth/logout', post()),
  getNotify: () => req<NotifyConfig>('/notify'),
  updateNotify: (cfg: NotifyConfig) => req<NotifyConfig>('/notify', put(cfg)),
  testNotify: () => req<{ results: string[] }>('/notify/test', post()),
  getSystemSettings: () => req<SystemSettings>('/settings/system'),
  updateSystemSettings: (payload: { panel_password?: string; watch?: SystemSettings['watch']; edition?: 'full' | 'lite'; public_url?: string }) =>
    req<SystemSettings>('/settings/system', put(payload)),
  getAi: () => req<AiAccess>('/ai'),
  createAiToken: (b: { name: string; can_act: boolean; free_exec: boolean }) => req<{ id: string; token: string }>('/ai/tokens', post(b)),
  deleteAiToken: (id: string) => req(`/ai/tokens/${id}`, { method: 'DELETE' }),
  settleAiRequest: (id: string, ok: boolean) => req(`/ai/requests/${id}/${ok ? 'approve' : 'reject'}`, post()),
  getSecurity: () => req<SecuritySettings>('/settings/security'),
  totpSetup: () => req<{ secret: string; uri: string }>('/settings/security/totp/setup', post()),
  totpEnable: (code: string) => req('/settings/security/totp/enable', post({ code })),
  totpDisable: (code: string) => req('/settings/security/totp/disable', post({ code })),
  createApiToken: (name: string) => req<{ id: string; token: string }>('/settings/security/tokens', post({ name })),
  revokeToken: (id: string) => req(`/settings/security/tokens/${id}`, { method: 'DELETE' }),
  rotateMasterKey: () => req<{ master_key_fingerprint: string }>('/settings/security/rotate-key', post()),
  backupExport: (password: string) => req<BackupEnvelope>('/backup/export', post({ password })),
  backupImport: (password: string, backup: BackupEnvelope, mode: 'merge' | 'replace') =>
    req<{ added: number; skipped: number; mode: string }>('/backup/import', post({ password, backup, mode })),

  // fleet
  fleetOverview: (accountId?: string) => req<FleetOverviewResp>(withQ('/fleet/overview', accountId ? `account_id=${enc(accountId)}` : '')),
  fleetInstances: (accountId?: string) => req<FleetInstance[]>(withQ('/fleet/instances', accountId ? `account_id=${enc(accountId)}` : '')),
  fleetInstancesWithErrors: (accountId?: string) =>
    req<{ items: FleetInstance[]; errors: { account_id: string; account_name: string; region: string; error: string }[] }>(
      withQ('/fleet/instances?with_errors=true', accountId ? `account_id=${enc(accountId)}` : ''),
    ),
  batchSetGroup: (account_ids: string[], group: string | null) =>
    req<{ updated: number; group: string | null }>('/accounts/batch-group', {
      method: 'POST',
      body: JSON.stringify({ account_ids, group }),
    }),
  getProxyPool: () => req<ProxyPool>('/proxy-pool'),
  setProxyPool: (proxies: string[], assign_missing: boolean) => req<ProxyPool & { assigned: number }>('/proxy-pool', put({ proxies, assign_missing })),
  batchSetProxy: (account_ids: string[], proxies: string[]) =>
    req<{ updated: number; pool_size: number }>('/accounts/batch-proxy', post({ account_ids, proxies })),
  batchSyncAccounts: (account_ids: string[]) =>
    req<{ synced: number; failed: number }>('/accounts/batch-sync', post({ account_ids })),
  fleetBatchGrab: (payload: GrabPayload & { account_ids: string[] }) =>
    req<{ started: GrabJobView[]; failed: { account: string; error: string }[]; generated_key?: UsedSshKey | null }>('/fleet/grab', post(payload)),
  fleetBatchOpenPorts: (account_ids: string[]) =>
    req<{ results: { account: string; ok: boolean; opened_lists?: number; error?: string }[] }>('/fleet/open-all-ports', post({ account_ids })),
}

/**
 * Deliver a console-generated key to a quick-import session (public, token-gated endpoint).
 * Retries while the new key is still propagating.
 */
export async function deliverQuickImport(
  token: string,
  payload: { ini_config: string; private_key_pem: string; source: string },
  onWait?: (attempt: number) => void,
): Promise<AccountSummary> {
  for (let i = 0; i < 12; i++) {
    const res = await fetch(`/api/qi/${token}`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(payload) })
    const d = await res.json().catch(() => ({}))
    if (res.ok) return d.account as AccountSummary
    if (!d.retry) throw new Error(d.error || `HTTP ${res.status}`)
    onWait?.(i + 1)
    await new Promise((r) => setTimeout(r, 10_000))
  }
  throw new Error('等待密钥生效超时')
}
