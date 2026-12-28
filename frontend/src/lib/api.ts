export type PresetDomain = 'naming' | 'classify' | 'washing' | 'p115_guard'
type InheritanceMode = 'linked' | 'detached'
export type DeliveryMode = 'builtin_cinema_emby' | 'external_media_server' | 'hybrid_dual'
export type MediaSource = 'p115_primary' | 'local_nas' | 'existing_strm' | 'p115_local_hybrid'
export type LibraryDeliveryMode = 'strm' | 'hardlink' | 'cloud_direct'

interface ApiEnvelope<T> {
  data: T
  request_id: string
}

interface ProblemDetails {
  type: string
  title: string
  status: number
  code: string
  detail: string
  request_id: string
}

export class ApiClientError extends Error {
  readonly status: number
  readonly code: string
  readonly title: string
  readonly detail: string

  constructor(problem: ProblemDetails) {
    super(problem.detail)
    this.status = problem.status
    this.code = problem.code
    this.title = problem.title
    this.detail = problem.detail
  }
}

interface SystemHealthData {
  status: string
  service: string
  version: string
  /** Different after every server start. */
  boot_id: string
  database_ok: boolean
  cache_mode: 'tiered' | 'lite'
  valkey_connected?: boolean
  initialized: boolean
}

export interface OfficialPreset {
  id: string
  version: string
  domain: PresetDomain
  title: string
  subtitle: string
  recommended_for: string
  highlights: string[]
  config: Record<string, unknown>
}

export interface RecommendedScenarioBundle {
  delivery_mode: DeliveryMode
  media_source: MediaSource
  naming_preset_id: string
  classify_preset_id: string
  washing_preset_id: string
  p115_guard_preset_id: string
  default_library_delivery: LibraryDeliveryMode
  enabled_capabilities: string[]
  summary: string
}

export interface P115ClientOption {
  app: string
  ssoent: string
  group: string
  label: string
  description: string
  recommended: boolean
}

interface WizardStatusData {
  initialized: boolean
  scenario_matrix: RecommendedScenarioBundle[]
  preset_catalog: OfficialPreset[]
  p115_client_options: P115ClientOption[]
}

interface QrStartResponse {
  session_id: string
  qrcode_url: string
  client_app: string
  ssoent: string | null
  expires_in_sec: number
}

export interface QrPollResponse {
  status: 'waiting' | 'scanned' | 'confirmed' | 'cancelled' | 'expired'
  pending_credential_id: string | null
  p115_uid: string | null
  p115_user_name: string | null
  ssoent: string | null
}

export type P115AccountInputPayload =
  | { mode: 'skip' }
  | { mode: 'qr'; pending_credential_id: string; display_name?: string }
  | { mode: 'cookie'; cookie: string; client_app: string; display_name?: string }
  | { mode: 'openapi_qr'; pending_credential_id: string; display_name?: string }
  | {
      mode: 'openapi_token'
      access_token: string
      refresh_token?: string
      client_id?: string
      display_name?: string
    }

interface WizardBootstrapPayload {
  admin_username: string
  admin_password: string
  delivery_mode: DeliveryMode
  media_source: MediaSource
  presets: {
    domain: PresetDomain
    preset_id: string
    override_patch: Record<string, unknown>
  }[]
  p115: P115AccountInputPayload
  tmdb_api_key?: string
  library_delivery_mode: LibraryDeliveryMode
  media_root_path: string
  pending_cid?: string
  target_root_cid?: string
}

export interface SessionUserInfo {
  id: string
  username: string
  role: 'super_admin' | 'member' | 'guest'
  role_label: string
  allowed_library_ids: string[]
  max_content_rating: string | null
  max_concurrent_streams: number
  personal_p115_acct_id?: string | null
  playback_account_policy?: 'prefer' | 'strict' | string
  /** May browse the discovery page and request titles; administrators always may. */
  can_request: boolean
}

interface LoginResponse {
  user: SessionUserInfo
  expires_at: string
}

interface WizardBootstrapResponse {
  initialized: boolean
  admin_user: SessionUserInfo
  configured_presets: number
  encrypted_secrets_count: number
  storage_account_name: string | null
  libraries_count: number
}

export interface OverviewSecret {
  id: string
  group: 'drive' | 'search' | 'media' | 'notify' | 'other'
  /** The plugin, 115 account or feature using it. */
  owner: string
  /** The setting it was filled into. */
  item: string
}

export interface StorageAccountSummary {
  id: string
  driver_type: string
  display_name: string
  account_role: string
  p115_uid: string | null
  p115_ssoent: string | null
  secret_id: string | null
  guard_state: string
  guard_reason: string | null
  health_score: number
  max_concurrency: number
  enabled: boolean
  daily_traffic_limit_bytes: number | null
  created_at: string
}

export interface LibraryRecord {
  id: string
  name: string
  media_kind: string
  root_path: string
  delivery_mode: string
  cloud_action: string
  pending_cid: string | null
  target_root_cid: string | null
  storage_account_id?: string | null
  local_artifacts?: Record<string, unknown>
  item_count?: number
}

export type FsSourceType = 'p115' | 'local'

export interface FsBreadcrumb {
  id: string
  name: string
  path: string
}

export interface FsEntry {
  id: string
  parent_id: string
  name: string
  path: string
  is_dir: boolean
  size_bytes: number
  mtime_epoch: number | null
  extension: string | null
  pickcode: string | null
  sha1: string | null
}

interface FsListPage {
  source_type: FsSourceType
  account_id: string | null
  current_path: string
  parent_path: string | null
  breadcrumbs: FsBreadcrumb[]
  page: number
  page_size: number
  total: number
  items: FsEntry[]
}

interface LocalRootInfo {
  id: string
  label: string
  path: string
  description: string
  exists: boolean
  writable: boolean
}

/** A drive provided by a plugin; it has no 115-only features and is managed in the plugin center. */
export function isPluginDrive(account: StorageAccountSummary | undefined) {
  return account?.driver_type.startsWith('plugin:') ?? false
}

interface FsSourcesResponse {
  local_roots: LocalRootInfo[]
  p115_accounts: StorageAccountSummary[]
}

export interface AccountProbeReport {
  account_id: string
  online: boolean
  auth_mode: string
  user_id: number | null
  user_name: string | null
  is_vip: boolean | null
  guard_state: string
  health_score: number
  total_bytes: number | null
  used_bytes: number | null
  remain_bytes: number | null
  error: string | null
}

export interface StoragePathsConfig {
  cache_images_dir: string
  local_media_dir: string
  external_export_enabled: boolean
  strm_root_dir: string
  export_strm: boolean
  export_nfo: boolean
  export_subtitles: boolean
  export_artwork: boolean
  strm_base_url: string
}

interface StoragePathsResponse {
  config: StoragePathsConfig
  local_roots: LocalRootInfo[]
}

interface OverviewPresetItem {
  domain: PresetDomain
  domain_label: string
  preset_id: string
  preset_title: string
  preset_version: string
  inheritance_mode: InheritanceMode
  current_revision: number
  effective_config: Record<string, unknown>
  override_patch: Record<string, unknown>
}

interface SystemOverviewData {
  service: string
  version: string
  cache_mode: 'tiered' | 'lite'
  valkey_connected?: boolean
  database_ok: boolean
  vault_active: boolean
  vault_key_version: number
  user: {
    id: string
    username: string
    role: string
    role_label: string
  }
  secrets: OverviewSecret[]
  storage_accounts: StorageAccountSummary[]
  libraries: LibraryRecord[]
  media_bytes: number
  presets: OverviewPresetItem[]
}

export interface PresetDomainView {
  domain: PresetDomain
  display_name: string
  description: string
  active_preset_id: string
  active_preset_version: string
  inheritance_mode: InheritanceMode
  override_patch: Record<string, unknown>
  effective_config: Record<string, unknown>
  current_revision: number
  updated_at: string | null
  options: OfficialPreset[]
}

interface PresetRevisionRow {
  domain: PresetDomain
  revision_no: number
  preset_id: string
  preset_version: string
  inheritance_mode: InheritanceMode
  override_patch: Record<string, unknown>
  effective_snapshot: Record<string, unknown>
  change_summary: string | null
  created_at: string
}

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const headers = new Headers(init?.headers)
  if (init?.body && !headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json')
  }

  const res = await fetch(path, {
    credentials: 'same-origin',
    ...init,
    headers,
  })

  const payload = await res.json().catch(() => null)

  if (!res.ok) {
    if (payload && typeof payload === 'object' && 'detail' in payload) {
      throw new ApiClientError(payload as ProblemDetails)
    }
    throw new ApiClientError({
      type: 'about:blank',
      title: '请求失败',
      status: res.status,
      code: 'HTTP_ERROR',
      detail: `服务响应异常（状态码 ${res.status}）`,
      request_id: '',
    })
  }

  return (payload as ApiEnvelope<T>).data
}

type QueryParams = Record<string, string | number | boolean | null | undefined>

function withQuery(path: string, params: QueryParams): string {
  const sp = new URLSearchParams()
  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value !== null && value !== '') sp.set(key, String(value))
  }
  const qs = sp.toString()
  return qs ? `${path}?${qs}` : path
}

function sendJson<T>(
  method: 'POST' | 'PUT' | 'PATCH' | 'DELETE',
  path: string,
  body?: unknown,
  init?: RequestInit,
): Promise<T> {
  return request<T>(path, {
    ...init,
    method,
    ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
  })
}

const postJson = <T>(path: string, body?: unknown, init?: RequestInit) =>
  sendJson<T>('POST', path, body, init)
const putJson = <T>(path: string, body?: unknown, init?: RequestInit) =>
  sendJson<T>('PUT', path, body, init)
const patchJson = <T>(path: string, body?: unknown, init?: RequestInit) =>
  sendJson<T>('PATCH', path, body, init)
const del = <T>(path: string, body?: unknown, init?: RequestInit) =>
  sendJson<T>('DELETE', path, body, init)

export function fetchSystemHealth() {
  return request<SystemHealthData>('/api/v1/system/health')
}

export function fetchWizardStatus() {
  return request<WizardStatusData>('/api/v1/wizard/status')
}

export function startP115Qr(clientApp: string) {
  return postJson<QrStartResponse>('/api/v1/wizard/115/qr/start', { client_app: clientApp })
}

export function pollP115Qr(sessionId: string, signal?: AbortSignal) {
  return postJson<QrPollResponse>('/api/v1/wizard/115/qr/poll', { session_id: sessionId }, { signal })
}

export function startWizardOpenApiQr(clientId: string) {
  return postJson<QrStartResponse>('/api/v1/wizard/115/openapi/qr/start', { client_id: clientId })
}

export function pollWizardOpenApiQr(sessionId: string, signal?: AbortSignal) {
  return postJson<QrPollResponse>('/api/v1/wizard/115/openapi/qr/poll', { session_id: sessionId }, { signal })
}

export function submitWizardBootstrap(payload: WizardBootstrapPayload) {
  return postJson<WizardBootstrapResponse>('/api/v1/wizard/bootstrap', payload)
}

export function login(payload: { username: string; password: string; remember_me: boolean }) {
  return postJson<LoginResponse>('/api/v1/auth/login', payload)
}

export function logout() {
  return postJson<{ logged_out: boolean }>('/api/v1/auth/logout')
}

export function fetchMe() {
  return request<SessionUserInfo>('/api/v1/auth/me')
}

export function fetchOverview() {
  return request<SystemOverviewData>('/api/v1/system/overview')
}

export interface NowPlayingRow {
  user_id: string | null
  username: string | null
  client: string | null
  device: string | null
  ip: string | null
  account_name: string | null
  delivery: 'direct' | 'share' | 'borrow' | 'drive' | 'local' | 'transcode'
  transcode: string | null
  media_file_id: string
  media_item_id: string | null
  title: string
  episode: string | null
  poster_path: string | null
  position_ms: number | null
  duration_ms: number | null
  state: 'playing' | 'paused' | 'starting'
  started_at: string
  idle_secs: number
}

export function fetchNowPlaying() {
  return request<NowPlayingRow[]>('/api/v1/system/now-playing')
}

export interface SystemUsage {
  uptime_secs: number
  cpu_cores: number
  /** Percent of the whole machine, oldest first; empty where the server cannot read it. */
  cpu: { host: number; process: number }[]
  cpu_readings: number
  host_memory: { total: number; free: number } | null
  containers: { name: string; bytes: number }[]
  disks: { folders: string[]; total: number; free: number }[]
  account_traffic: Record<string, number>
}

export function fetchSystemUsage() {
  return request<SystemUsage>('/api/v1/system/usage')
}

export interface ReleaseNotes {
  version: string
  date: string
  added: string[]
  improved: string[]
  fixed: string[]
}

interface UpdateStatus {
  current: string
  commit: string | null
  image: string
  latest: string | null
  update_available: boolean
  can_apply: boolean
  blocked_reason: string | null
  checked_at: string
  error: string | null
}

export function fetchUpdateStatus(force = false) {
  return request<UpdateStatus>(`/api/v1/system/update${force ? '?force=true' : ''}`)
}

/** What the available update changes, or the running version when there is none. */
export function fetchUpdateNotes() {
  return request<ReleaseNotes[]>('/api/v1/system/update/notes')
}

export function restartServer() {
  return postJson<{ started: boolean }>('/api/v1/system/restart')
}

export function applyUpdate() {
  return postJson<{ started: boolean; from: string }>('/api/v1/system/update')
}

export function fetchClientApps() {
  return request<P115ClientOption[]>('/api/v1/accounts/115/client-apps')
}

export function fetchAccounts() {
  return request<StorageAccountSummary[]>('/api/v1/accounts')
}

export interface PoolAccountStatus {
  id: string
  display_name: string
  account_role: string
  enabled: boolean
  guard_state: string
  health_score: number
  max_concurrency: number
  daily_traffic_limit_bytes: number | null
  today_bytes: number
  today_streams: number
  active_streams: number
  latency_p95_ms: number | null
  bandwidth_mbps: number | null
  score: number | null
  gate: string | null
}

interface PlaybackPoolOverview {
  settings: { pool_only: boolean }
  accounts: PoolAccountStatus[]
}

export function fetchPlaybackPool() {
  return request<PlaybackPoolOverview>('/api/v1/playback-pool')
}

export function updatePlaybackPoolSettings(settings: { pool_only: boolean }) {
  return putJson<{ pool_only: boolean }>('/api/v1/playback-pool/settings', settings)
}

export function speedtestAccount(accountId: string) {
  return postJson<{ bytes: number; elapsed_ms: number; mbps: number; link_ms: number }>(`/api/v1/accounts/${accountId}/speedtest`)
}

export function startConsole115Qr(clientApp: string) {
  return postJson<QrStartResponse>('/api/v1/accounts/115/qr/start', { client_app: clientApp })
}

export function pollConsole115Qr(sessionId: string, signal?: AbortSignal) {
  return postJson<QrPollResponse>('/api/v1/accounts/115/qr/poll', { session_id: sessionId }, { signal })
}

export function startConsoleOpenApiQr(clientId: string) {
  return postJson<QrStartResponse>('/api/v1/accounts/115/openapi/qr/start', { client_id: clientId })
}

export function pollConsoleOpenApiQr(sessionId: string, signal?: AbortSignal) {
  return postJson<QrPollResponse>('/api/v1/accounts/115/openapi/qr/poll', { session_id: sessionId }, { signal })
}

export function create115Account(payload: { account_role: string; p115: P115AccountInputPayload }) {
  return postJson<StorageAccountSummary>('/api/v1/accounts/115', payload)
}

export interface AccountRemovalImpact {
  /** Another login of the same 115 user takes everything over. */
  handed_over: boolean
  titles: number
  holds_workspace: boolean
}

export function fetchAccountRemovalImpact(accountId: string) {
  return request<AccountRemovalImpact>(`/api/v1/accounts/${accountId}/removal-impact`)
}

export function deleteAccount(accountId: string) {
  return del<{ deleted: boolean }>(`/api/v1/accounts/${accountId}`)
}

export function updateAccount(
  accountId: string,
  payload: {
    display_name?: string
    account_role?: string
    enabled?: boolean
    max_concurrency?: number
    daily_traffic_limit_bytes?: number
  },
) {
  return patchJson<StorageAccountSummary>(`/api/v1/accounts/${accountId}`, payload)
}

export function probeAccount(accountId: string) {
  return postJson<AccountProbeReport>(`/api/v1/accounts/${accountId}/probe`)
}

export function resetAccountGuard(accountId: string) {
  return postJson<StorageAccountSummary>(`/api/v1/accounts/${accountId}/guard/reset`)
}

export function fetchFsSources() {
  return request<FsSourcesResponse>('/api/v1/fs/sources')
}

export function listFs(params: {
  source_type: FsSourceType
  account_id?: string
  path?: string
  page?: number
  page_size?: number
  dirs_only?: boolean
  query?: string
}) {
  return request<FsListPage>(
    withQuery('/api/v1/fs/list', {
      source_type: params.source_type,
      account_id: params.account_id,
      path: params.path,
      page: params.page,
      page_size: params.page_size,
      dirs_only: params.dirs_only || undefined,
      query: params.query?.trim(),
    }),
  )
}

export function mkdirFs(payload: {
  source_type: FsSourceType
  account_id?: string
  parent_path: string
  name: string
}) {
  return postJson<FsEntry>('/api/v1/fs/mkdir', payload)
}

export function renameFs(payload: {
  source_type: FsSourceType
  account_id?: string
  path: string
  new_name: string
}) {
  return postJson<{ affected: number }>('/api/v1/fs/rename', payload)
}

export function moveFs(payload: {
  source_type: FsSourceType
  account_id?: string
  paths: string[]
  target_dir: string
}) {
  return postJson<{ affected: number }>('/api/v1/fs/move', payload)
}

export function copyFs(payload: {
  source_type: FsSourceType
  account_id?: string
  paths: string[]
  target_dir: string
}) {
  return postJson<{ affected: number }>('/api/v1/fs/copy', payload)
}

export function deleteFs(payload: {
  source_type: FsSourceType
  account_id?: string
  paths: string[]
}) {
  return postJson<{ affected: number }>('/api/v1/fs/delete', payload)
}

interface RecycleBinEntry {
  id: string
  name: string
  is_dir: boolean
  size_bytes: number
  deleted_at: number | null
  parent_name: string | null
}

interface RecycleBinPage {
  entries: RecycleBinEntry[]
  total: number
  page: number
  page_size: number
  password_required: boolean
}

export function fetchRecycleBin(accountId: string, page: number) {
  return request<RecycleBinPage>(`/api/v1/fs/recycle?account_id=${accountId}&page=${page}`)
}

export function restoreRecycled(payload: { account_id: string; ids: string[] }) {
  return postJson<{ restored: number; failed: string[] }>('/api/v1/fs/recycle/restore', payload)
}

export function deleteRecycled(payload: { account_id: string; ids: string[]; password?: string }) {
  return postJson<{ affected: number }>('/api/v1/fs/recycle/delete', payload)
}

export function clearRecycleBin(payload: { account_id: string; password?: string }) {
  return postJson<{ cleared: boolean }>('/api/v1/fs/recycle/clear', payload)
}

export function uploadLocalTo115(payload: {
  account_id: string
  local_paths: string[]
  target_cid: string
  target_dir_label?: string
}) {
  return postJson<OutboxJobRecord>('/api/v1/fs/upload-to-115', payload)
}

export interface BrandingSettings {
  cinema_name: string
  emby_server_name: string
}

export function fetchBrandingSettings() {
  return request<BrandingSettings>('/api/v1/settings/branding')
}

export function updateBrandingSettings(payload: BrandingSettings) {
  return putJson<BrandingSettings>('/api/v1/settings/branding', payload)
}

export function fetchStoragePaths() {
  return request<StoragePathsResponse>('/api/v1/settings/storage-paths')
}

export function updateStoragePaths(payload: StoragePathsConfig) {
  return putJson<StoragePathsResponse>('/api/v1/settings/storage-paths', payload)
}

export function fetchLibraries() {
  return request<LibraryRecord[]>('/api/v1/libraries')
}

export function updateLibrary(
  libraryId: string,
  payload: {
    root_path?: string
    delivery_mode?: LibraryDeliveryMode
    cloud_action?: string
    pending_cid?: string | null
    target_root_cid?: string | null
    storage_account_id?: string | null
    local_artifacts?: Record<string, unknown>
  },
) {
  return patchJson<LibraryRecord>(`/api/v1/libraries/${libraryId}`, payload)
}

export function syncLibrariesFromPreset(payload: {
  root_path: string
  delivery_mode: LibraryDeliveryMode
  pending_cid?: string
  target_root_cid?: string
}) {
  return postJson<LibraryRecord[]>('/api/v1/libraries/sync-from-preset', payload)
}

export function fetchPresets() {
  return request<PresetDomainView[]>('/api/v1/presets')
}

export function updatePreset(
  domain: PresetDomain,
  payload: {
    preset_id: string
    inheritance_mode: InheritanceMode
    override_patch: Record<string, unknown>
    change_summary?: string
  },
) {
  return putJson<PresetDomainView>(`/api/v1/presets/${domain}`, payload)
}

export function fetchPresetRevisions(domain: PresetDomain) {
  return request<PresetRevisionRow[]>(`/api/v1/presets/${domain}/revisions`)
}

export function rollbackPreset(domain: PresetDomain, revisionNo: number) {
  return postJson<PresetDomainView>(`/api/v1/presets/${domain}/rollback`, { revision_no: revisionNo })
}

/** Derives human-readable preview names from any built-in or evaluated classify preset config. */
export function previewClassifyLibraries(config: Record<string, unknown>, baseRoot = '/media') {
  const cleanBase = baseRoot.trim().replace(/\/+$/, '') || '/media'
  const rules = Array.isArray(config.rules) ? config.rules : []
  const seen = new Set<string>()
  const out: { name: string; rootPath: string }[] = []

  for (const r of rules) {
    if (!r || typeof r !== 'object') continue
    const rawDir = (r as { target_dir?: unknown }).target_dir
    if (typeof rawDir !== 'string') continue
    const cleanDir = rawDir.trim().replace(/^\/+|\/+$/g, '')
    if (!cleanDir) continue
    const fullPath = `${cleanBase}/${cleanDir}`
    if (seen.has(fullPath)) continue
    seen.add(fullPath)
    const parts = cleanDir.split('/').filter(Boolean)
    const name =
      parts.length === 2 && (parts[1] === '剧场版' || parts[1] === '连载番剧')
        ? `${parts[0]}${parts[1]}`
        : (parts[parts.length - 1] ?? cleanDir)
    out.push({ name, rootPath: fullPath })
  }
  return out
}

export function formatRelativeTime(iso: string, dateAfterDays?: number): string {
  const mins = Math.max(0, Math.round((Date.now() - Date.parse(iso)) / 60000))
  if (mins < 1) return '刚刚'
  if (mins < 60) return `${mins} 分钟前`
  if (mins < 60 * 24) return `${Math.floor(mins / 60)} 小时前`
  const days = Math.floor(mins / 60 / 24)
  if (dateAfterDays !== undefined && days >= dateAfterDays) {
    return new Date(iso).toLocaleDateString()
  }
  return `${days} 天前`
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB', 'TB', 'PB']
  let val = bytes
  let idx = 0
  while (val >= 1024 && idx < units.length - 1) {
    val /= 1024
    idx++
  }
  return `${val >= 10 || idx === 0 ? val.toFixed(0) : val.toFixed(1)} ${units[idx]}`
}

// ---------- Media Engine Slice 3 DTOs & APIs ----------

interface ScraperConfig {
  language: string
  base_url: string | null
  image_base_url: string | null
}

interface ScraperSettingsResponse {
  config: ScraperConfig
  tmdb_configured: boolean
  ffprobe_available: boolean
}

interface TmdbProbeResult {
  ok: boolean
  auth_mode: string
  language: string
  sample_title: string | null
  message: string
}

export type ScanSourceMode = 'library' | 'p115_dir' | 'p115_life_events' | 'local_dir'
export type OrganizeActionMode = 'dry_run' | 'organize'

interface OrganizeScanRequest {
  source_mode: ScanSourceMode
  action_mode: OrganizeActionMode
  library_id?: string
  account_id?: string
  remote_cid?: string
  local_dir?: string
  max_items?: number
  run_probe?: boolean
}

export interface OrganizeAuditSummary {
  source_file_name: string
  source_dir: string
  target_file_name: string | null
  target_dir: string | null
  file_size_bytes: number
  media_source: string | null
  tmdb_id: number | null
  imdb_id: string | null
  match_route: string | null
  title: string | null
  original_title: string | null
  release_year: number | null
  media_kind: string | null
  rating_tmdb: number | null
  library_name: string | null
  classify_subdir: string | null
  season_number: number | null
  episode_number: number | null
  episode_title: string | null
  season_rule: string | null
  season_episode_count: number | null
  total_seasons: number | null
  total_episodes: number | null
  series_status: string | null
  washing_score: number | null
  spec_tags: MediaSpecTags | null
  applied_rules: string[]
  action_taken: string | null
  generated_local_paths: string[]
}

export interface OrganizeItemOutcome {
  file_name: string
  source_path: string
  status: string
  tmdb_id: number | null
  title: string | null
  media_kind: string | null
  target_path: string | null
  washing_score: number | null
  message: string
  log_id: string | null
  media_item_id: string | null
  media_file_id: string | null
  audit?: OrganizeAuditSummary | null
}

interface PrewarmReport {
  downloaded: number
  deduplicated: number
  thumbnails_generated: number
  failed: number
}

export interface OrganizeBatchReport {
  discovered: number
  indexed: number
  needs_manual_fix: number
  duplicates: number
  skipped: number
  failed: number
  prewarm: PrewarmReport
  notices: string[]
  items: OrganizeItemOutcome[]
  pending_probe_file_ids: string[]
}

interface MediaScanTaskStatus {
  task_id: string
  status: 'running' | 'completed' | 'failed'
  source_mode: ScanSourceMode
  action_mode: OrganizeActionMode
  label: string
  started_at: string
  finished_at: string | null
  report: OrganizeBatchReport | null
  error: string | null
}

type ScanTriggerResponse =
  | { mode: 'dry_run'; report: OrganizeBatchReport }
  | { mode: 'async_task'; task: MediaScanTaskStatus }

export interface MediaSpecTags {
  resolution: string | null
  source: string | null
  dynamic_range: string | null
  video_codec: string | null
  audio_codec: string | null
  audio_channels?: string | null
  bit_depth?: string | null
  subtitle_tag: string | null
  edition: string | null
  release_group: string | null
}

interface ParsedMedia {
  original_name: string
  cleaned_name: string
  title: string
  alternate_title: string | null
  year: number | null
  year_is_title_part: boolean
  season: number | null
  episodes: number[]
  is_special: boolean
  date_episode: string | null
  kind_hint: 'movie' | 'series' | 'unknown'
  spec_tags: MediaSpecTags
  applied_rules: string[]
}

export interface ParsePreviewResult {
  l0_outcome: {
    Accept?: { anchors: unknown[] }
    SkippedUnsupported?: { reason: string }
    Filtered?: { reason: string }
  }
  parsed: ParsedMedia
  washing_score: number
  sample_rendered_path: string | null
}

interface MediaItemRecord {
  id: string
  library_id: string
  media_kind: string
  media_source: string
  media_external_id: string
  title: string
  original_title: string | null
  release_year: number | null
  content_rating: string | null
  overview: string | null
  poster_path: string | null
  backdrop_path: string | null
  origin_countries: string[]
  genre_ids: number[]
  pinyin_initials: string
  pinyin_full: string
  rating_tmdb: number | null
  rating_imdb: number | null
  imdb_id: string | null
  douban_id: string | null
  bangumi_id: string | null
  metadata_json?: {
    genres?: string[]
    tagline?: string
    status?: string
    logo_sha?: string | null
    /** Movies only: the film series it belongs to. */
    collection?: { id: number; name: string } | null
  }
  created_at: string
  updated_at: string
}

interface MediaSeasonRecord {
  id: string
  media_item_id: string
  season_number: number
  title: string | null
  episode_count: number
  overview: string | null
}

interface MediaEpisodeRecord {
  id: string
  media_item_id: string
  season_id: string
  season_number: number
  episode_number: number
  title: string | null
  air_date: string | null
  runtime_sec: number | null
  overview: string | null
  still_path: string | null
}

interface MediaFileRecord {
  id: string
  media_item_id: string
  episode_id: string | null
  local_or_strm_path: string
  size_bytes: number
  washing_score: number
  manual_locked: boolean
  spec_tags: Partial<MediaSpecTags>
  sha1: string | null
  duration_ms: number | null
  probe_status: string
  version_slot: string
  created_at: string
}

export interface MediaStreamRecord {
  id: string
  media_file_id: string
  stream_index: number
  stream_type: 'video' | 'audio' | 'subtitle' | 'attachment'
  codec_name: string
  codec_profile: string | null
  language: string | null
  title: string | null
  width: number | null
  height: number | null
  frame_rate: number | null
  bit_depth: number | null
  dynamic_range: string | null
  dv_profile: number | null
  channels: number | null
  channel_layout: string | null
  is_default: boolean
  is_text_subtitle: boolean
}

export type RuleStage = 'exclude' | 'shield' | 'replace' | 'episode_offset'

export interface RecognitionRuleRecord {
  id: string
  name: string
  rule_stage: RuleStage
  pattern: string
  replacement: string | null
  episode_offset: number | null
  season_scope: number | null
  uses_lookaround: boolean
  priority: number
  enabled: boolean
  created_at: string
  updated_at: string
}

export interface CandidateMatchItem {
  media_source: string
  media_external_id: string
  media_kind: string
  title: string
  original_title: string | null
  release_year: number | null
  overview: string | null
}

export interface OrganizeLogRecord {
  id: string
  source_path: string
  target_path: string | null
  media_item_id: string | null
  media_file_id: string | null
  status: string
  error_message: string | null
  parse_snapshot: {
    parsed?: ParsedMedia
    top_candidates?: [CandidateMatchItem, number][]
    classify_subdir?: string
    matched_tmdb_id?: number
    audit?: OrganizeAuditSummary | null
  }
  action_taken: string | null
  created_at: string
  updated_at: string
}

export function fetchScraperSettings() {
  return request<ScraperSettingsResponse>('/api/v1/settings/scraper')
}

export function updateScraperSettings(payload: {
  language: string
  base_url?: string | null
  image_base_url?: string | null
  tmdb_api_key?: string | null
}) {
  return putJson<ScraperSettingsResponse>('/api/v1/settings/scraper', payload)
}

interface RatingSettingsResponse {
  mdblist_configured: boolean
}

export function fetchRatingSettings() {
  return request<RatingSettingsResponse>('/api/v1/settings/ratings')
}

/** An empty key removes the stored one. */
export function updateRatingSettings(mdblistApiKey: string) {
  return putJson<RatingSettingsResponse>('/api/v1/settings/ratings', { mdblist_api_key: mdblistApiKey })
}

export function testScraperConnection() {
  return postJson<TmdbProbeResult>('/api/v1/settings/scraper/test')
}

export interface MediaProbeSettings {
  backfill_max_files: number
  interval_secs: number
  include_shares: boolean
  auto_probe_on_ingest: boolean
  auto_probe_include_shares: boolean
}

interface ProbeQueueStats {
  pending_total: number
  pending_shares: number
  probed_total: number
  failed_total: number
}

export interface MediaProbeSettingsResponse {
  settings: MediaProbeSettings
  ffprobe_available: boolean
  stats: ProbeQueueStats
}

export function fetchMediaProbeSettings() {
  return request<MediaProbeSettingsResponse>('/api/v1/settings/media-probe')
}

export function probeAllMedia() {
  return postJson<OutboxJobRecord>('/api/v1/settings/media-probe/probe-all')
}

export function updateMediaProbeSettings(payload: MediaProbeSettings) {
  return putJson<MediaProbeSettingsResponse>('/api/v1/settings/media-probe', payload)
}

interface ProxySettings {
  enabled: boolean
  url: string
  username: string
  password_configured: boolean
}

interface ProxyTestResult {
  via_proxy: boolean
  status: number
  elapsed_ms: number
}

export function fetchProxySettings() {
  return request<ProxySettings>('/api/v1/settings/network-proxy')
}

export function updateProxySettings(payload: {
  enabled: boolean
  url: string
  username: string
  password?: string | null
  clear_password?: boolean
}) {
  return putJson<ProxySettings>('/api/v1/settings/network-proxy', payload)
}

export function testProxySettings() {
  return postJson<ProxyTestResult>('/api/v1/settings/network-proxy/test')
}

export interface TranscodeSettings {
  enabled: boolean
  hardware: boolean
  max_jobs: number
  /** Ask viewers outside the home network before converting. */
  confirm_remote: boolean
  /** Converted segments kept for reuse; 0 keeps only what playback needs. */
  cache_gb: number
  cache_days: number
}

export interface TranscodeSettingsResponse extends TranscodeSettings {
  detected: {
    available: boolean
    version: string | null
    device: string | null
    driver: string | null
    reason: string | null
  }
  running: {
    title: string
    width: number
    height: number
    decode: 'gpu' | 'cpu'
    /** `null` for SDR films. */
    tone: 'gpu' | 'cpu' | null
    encode: 'gpu' | 'cpu'
  }[]
  cache_bytes: number
  viewer: { place: 'local' | 'remote' | 'unknown'; address: string | null }
}

export function fetchTranscodeSettings() {
  return request<TranscodeSettingsResponse>('/api/v1/settings/transcoding')
}

export function updateTranscodeSettings(payload: TranscodeSettings) {
  return putJson<TranscodeSettingsResponse>('/api/v1/settings/transcoding', payload)
}

export function triggerMediaScan(payload: OrganizeScanRequest) {
  return postJson<ScanTriggerResponse>('/api/v1/media/scan', payload)
}

export function previewMediaParse(payload: {
  file_name: string
  parent_dir?: string
  grandparent_dir?: string
}) {
  return postJson<ParsePreviewResult>('/api/v1/media/parse-preview', payload)
}

export function probeMediaFile(fileId: string) {
  return postJson<{ duration_ms: number | null; streams: unknown[] }>(`/api/v1/media/${fileId}/probe`)
}

export function fetchRecognitionRules() {
  return request<RecognitionRuleRecord[]>('/api/v1/rules/recognition')
}

export function createRecognitionRule(payload: {
  name: string
  rule_stage: RuleStage
  pattern: string
  replacement?: string | null
  episode_offset?: number | null
  season_scope?: number | null
  uses_lookaround?: boolean
  priority?: number
  enabled?: boolean
}) {
  return postJson<RecognitionRuleRecord>('/api/v1/rules/recognition', payload)
}

export function updateRecognitionRule(
  id: string,
  payload: {
    enabled?: boolean
    priority?: number
    pattern?: string
    replacement?: string | null
  },
) {
  return putJson<RecognitionRuleRecord>(`/api/v1/rules/recognition/${id}`, payload)
}

export function deleteRecognitionRule(id: string) {
  return del<{ deleted: boolean }>(`/api/v1/rules/recognition/${id}`)
}

interface OrganizeLogPage {
  items: OrganizeLogRecord[]
  total: number
  page: number
  page_size: number
  status_counts: Record<string, number>
}

export function fetchOrganizeLogs(params: {
  status?: string
  q?: string
  page?: number
  pageSize?: number
}) {
  return request<OrganizeLogPage>(
    withQuery('/api/v1/organize/logs', {
      status: params.status,
      q: params.q?.trim(),
      page: params.page,
      page_size: params.pageSize,
    }),
  )
}

/** Logs of one work, or of one title parsed from files bound to no work. */
export interface OrganizeLogGroup {
  key: string
  last_at: string
  files: number
  /** Every log in the group passing the filters. */
  log_ids: string[]
  title: string | null
  original_title: string | null
  release_year: number | null
  media_kind: string | null
  poster_path: string | null
  status_counts: Record<string, number> | null
  /** `[season, count]` pairs, season `null` for files without one. */
  seasons: [number | null, number][] | null
  /** The only log of a single-file group. */
  log: OrganizeLogRecord | null
}

interface OrganizeLogGroupPage {
  groups: OrganizeLogGroup[]
  total: number
  total_logs?: number
  page: number
  page_size: number
  status_counts: Record<string, number>
}

export function fetchOrganizeLogGroups(params: {
  status?: string
  q?: string
  page?: number
  pageSize?: number
}) {
  return request<OrganizeLogGroupPage>(
    withQuery('/api/v1/organize/log-groups', {
      status: params.status,
      q: params.q?.trim(),
      page: params.page,
      page_size: params.pageSize,
    }),
  )
}

/** Every log of one group in viewing order (season, episode, file name). */
export function fetchOrganizeGroupLogs(key: string, params: { status?: string; q?: string }) {
  return request<OrganizeLogRecord[]>(
    withQuery(`/api/v1/organize/log-groups/${encodeURIComponent(key)}/logs`, {
      status: params.status,
      q: params.q?.trim(),
    }),
  )
}

interface DeleteRecordsResult {
  deleted: number
  skipped: number
}

export interface CleanupRecordsRequest {
  statuses: string[]
  older_than_days?: number
  dry_run: boolean
}

export interface CleanupRecordsResult {
  count: number
  dry_run: boolean
}

export function deleteOrganizeLogs(ids: string[]) {
  return postJson<DeleteRecordsResult>('/api/v1/organize/logs/batch/delete', { ids })
}

export function cleanupOrganizeLogs(body: CleanupRecordsRequest) {
  return postJson<CleanupRecordsResult>('/api/v1/organize/logs/cleanup', body)
}

/** A work picked for re-identify: a TMDb number, or `tt…` / `bgm-…` / `douban-…`. */
interface WorkReference {
  tmdb_id?: number
  reference?: string
}

/** Reads what the user typed into a work id field; `null` when it is not a usable id. */
export function parseWorkReference(raw: string): WorkReference | null {
  const t = raw.trim()
  if (!t) return {}
  if (/^\d+$/.test(t)) {
    const id = Number.parseInt(t, 10)
    return id > 0 ? { tmdb_id: id } : null
  }
  return /^(tt\d{5,10}|(imdb|tmdb(id)?|douban|bgm|bangumi)[=:-][a-z0-9]+)$/i.test(t)
    ? { reference: t }
    : null
}

export function reidentifyOrganizeLog(
  id: string,
  payload: WorkReference & { media_kind: 'movie' | 'tv' },
) {
  return postJson<OrganizeItemOutcome>(`/api/v1/organize/logs/${id}/reidentify`, payload)
}

export function rollbackOrganizeLog(id: string) {
  return postJson<OrganizeLogRecord>(`/api/v1/organize/logs/${id}/rollback`)
}

/** Result of a batch re-identification or rollback task. */
export interface LogBatchReport {
  total: number
  /** `{ log status afterwards: count }`. */
  statuses: Record<string, number>
  failures: { log_id: string; file_name: string; error: string }[]
}

/** Task topics that run a batch over organize logs and report a {@link LogBatchReport}. */
export const LOG_BATCH_TOPICS = ['organize.reidentify', 'organize.rollback']

/** Without `tmdb_id` each log runs through normal recognition again. */
export function batchReidentifyOrganizeLogs(
  payload: WorkReference & {
    ids?: string[]
    select_all?: boolean
    status?: string
    q?: string
    use_ai?: boolean
    media_kind: 'movie' | 'tv'
  },
) {
  return postJson<OutboxJobRecord>('/api/v1/organize/logs/batch/reidentify', payload)
}

export function batchRollbackOrganizeLogs(ids: string[]) {
  return postJson<OutboxJobRecord>('/api/v1/organize/logs/batch/rollback', { ids })
}

type UpgradeVerdict =
  | 'new'
  | 'upgrade'
  | 'excluded'
  | 'locked'
  | 'stop_reached'
  | 'not_better'

export interface PrecheckResult {
  name: string
  verdict: UpgradeVerdict
  admits: boolean
  score: number
  meets_min_accept: boolean
  held_score: number | null
  held_path: string | null
  matched: { media_item_id: string; title: string; release_year: number | null; media_kind: string } | null
  reason: string
}

export function precheckReleases(items: { name: string; parent?: string | null }[]) {
  return postJson<PrecheckResult[]>('/api/v1/washing/precheck', { items })
}

interface WashingRecomputeReport {
  scanned: number
  changed: number
  raised: number
  lowered: number
  stop_upgrade_score: number
  pending_before: number
  pending_after: number
}

export function recomputeWashing() {
  return postJson<WashingRecomputeReport>('/api/v1/washing/recompute')
}

export function setMediaFileLock(id: string, locked: boolean) {
  return putJson<{ id: string; locked: boolean }>(`/api/v1/media/files/${id}/lock`, { locked })
}

export type DedupOrigin = 'superseded' | 'parallel' | 'skipped_source'

interface DedupEntry {
  key: string
  origin: DedupOrigin
  path: string
  storage: 'p115' | 'local' | 'share' | 'none'
  washing_score: number | null
  size_bytes: number | null
}

export interface DedupGroup {
  media_item_id: string
  title: string
  release_year: number | null
  media_kind: string
  season_number: number | null
  episode_number: number | null
  keep: {
    file_id: string
    path: string
    washing_score: number
    manual_locked: boolean
    size_bytes: number
  }
  remove: DedupEntry[]
}

interface DedupPlan {
  groups: DedupGroup[]
  total_remove: number
  reclaim_bytes: number
}

export interface DedupExecItem {
  key: string
  ok: boolean
  error: string | null
}

export function fetchDedupPlan() {
  return request<DedupPlan>('/api/v1/dedup/plans')
}

export function executeDedup(keys: string[]) {
  return postJson<DedupExecItem[]>('/api/v1/dedup/plans/execute', { keys, confirm: true })
}

/** Whether a version replaced by a better one goes to the recycle bin right away. */
export interface ReplaceSettings {
  remove_old: boolean
}

export function fetchReplaceSettings() {
  return request<ReplaceSettings>('/api/v1/washing/replace')
}

export function updateReplaceSettings(settings: ReplaceSettings) {
  return putJson<ReplaceSettings>('/api/v1/washing/replace', settings)
}

export interface CloudWorkspaceConfig {
  account_id: string | null
  /** 115 user id of `account_id` once that account was removed. */
  account_uid?: string | null
  pending_cid: string | null
  pending_path: string | null
  library_root_cid: string | null
  library_root_path: string | null
  unrecognized_cid: string | null
  unrecognized_path: string | null
  move_unrecognized_on_organize: boolean
}

// ---------- 115 Share links ----------

export interface ShareEntry {
  id: string
  name: string
  is_dir: boolean
  size_bytes: number
  extension: string | null
}

export interface ShareListPage {
  share_code: string
  receive_code: string | null
  title: string | null
  cid: string
  page: number
  page_size: number
  total: number
  entries: ShareEntry[]
}

export function listShare(payload: {
  account_id: string
  link: string
  receive_code?: string
  cid?: string
  page?: number
  page_size?: number
}) {
  return postJson<ShareListPage>('/api/v1/shares/list', payload)
}

export function receiveShare(payload: {
  account_id: string
  link: string
  receive_code?: string
  file_ids: string[]
  target_cid: string
  organize_after: boolean
}) {
  return postJson<{ received: number; organize_task: MediaScanTaskStatus | null }>('/api/v1/shares/receive', payload)
}

export function ingestShare(payload: {
  account_id: string
  link: string
  receive_code?: string
  cid?: string
  dir_name?: string
  file_ids: string[]
}) {
  return postJson<{ task: MediaScanTaskStatus; saved: boolean }>('/api/v1/shares/ingest', payload)
}

export interface ShareLinkRow {
  account_id: string
  account_name: string
  share_code: string
  receive_code: string | null
  title: string | null
  valid: boolean
  long_term: boolean
  expires_at: string | null
  checked_at: string | null
  invalid_since: string | null
  failed_checks: number
  last_error: string | null
}

export type ShareKey = Pick<ShareLinkRow, 'account_id' | 'share_code'>

export const SHARE_TOPICS = ['share.patrol', 'share.purge', 'share.convert']

/** `https://115cdn.com/s/{code}?password={receive}` */
export function shareUrl(share: Pick<ShareLinkRow, 'share_code' | 'receive_code'>): string {
  const base = `https://115cdn.com/s/${share.share_code}`
  return share.receive_code ? `${base}?password=${encodeURIComponent(share.receive_code)}` : base
}

interface ShareLinkPage {
  items: ShareLinkRow[]
  total: number
  expired: number
  page: number
  page_size: number
}

export function listIngestedShares(page: number, pageSize: number) {
  return request<ShareLinkPage>(`/api/v1/shares/ingested?page=${page}&page_size=${pageSize}`)
}

/** Queues a patrol over every ingested share. */
export function validateShares() {
  return postJson<OutboxJobRecord>('/api/v1/shares/validate')
}

export function checkShare(share: ShareKey) {
  return postJson<ShareLinkRow>('/api/v1/shares/check', share)
}

/** Queues the removal of expired shares; none given means all of them. */
export function purgeShares(shares: ShareKey[] = []) {
  return postJson<OutboxJobRecord>('/api/v1/shares/purge', { shares })
}

/** Queues saving the selected shares' library files into the drive. */
export function convertShares(shares: ShareKey[]) {
  return postJson<OutboxJobRecord>('/api/v1/shares/convert', { shares })
}

export const SHARE_DIRECT_PLUGIN_ID = 'org.meridian.share-direct'

// ---------- Resource search (discover) ----------

interface ResourceCandidate {
  id: string
  title: string
  size_bytes: number | null
  source: string | null
  link: string | null
  seeders: number | null
  info_hash: string | null
  share_code: string | null
  resolution: string | null
  subtitle: string | null
  /** RFC 3339 in UTC; left out by sites that name no date. */
  published_at?: string
  extra?: {
    unlock_points?: number | null
    unlocked?: boolean
    pan?: string
    delivery?: string
    file_count?: number
    expandable?: boolean
    [key: string]: unknown
  }
}

export interface FoundRelease extends ResourceCandidate {
  matched: boolean
}

interface ResourceSourceResults {
  instance_id: string
  name: string
  unit: string
  releases: FoundRelease[]
  error: string | null
}

type TakeOutcome =
  | { kind: 'share'; account_id: string; link: string; receive_code: string | null }
  | { kind: 'download'; downloader: string }
  | { kind: 'rapid'; job_id: string; file_count: number }

export interface RapidPreviewFile {
  file_name: string
  sha1: string
  size_bytes: number
  episode_number?: number
  points?: number
}

export type RapidPreviewResponse =
  | {
      kind: 'rapid'
      folder_name?: string
      files: RapidPreviewFile[]
      total_points?: number
      total_bytes: number
    }
  | { kind: 'share'; url: string }
  | { kind: 'direct'; url: string }

export interface TakeResourceRequest {
  instance_id: string
  candidate: ResourceCandidate
  season?: number | null
  /** `request` is the media request it is taken for. */
  media?: { kind: string; tmdb_id: number; request?: string }
  selected_files?: string[]
}

export function searchResources(payload: {
  kind: string
  tmdb_id: number | null
  title: string
  original_title: string | null
  year: number | null
  season?: number | null
  instance_id: string
}) {
  return postJson<ResourceSourceResults[]>('/api/v1/discover/resources/search', payload)
}

export function previewRapidResource(payload: TakeResourceRequest) {
  return postJson<RapidPreviewResponse>('/api/v1/discover/resources/rapid-preview', payload)
}

export function takeResource(payload: TakeResourceRequest) {
  return postJson<TakeOutcome>('/api/v1/discover/resources/take', payload)
}

/** Default folders: the 115 ones, or those of the plugin drive `accountId`. */
export function fetchCloudWorkspace(accountId?: string) {
  const query = accountId ? `?account_id=${accountId}` : ''
  return request<CloudWorkspaceConfig>(`/api/v1/settings/cloud-workspace${query}`)
}

export function updateCloudWorkspace(payload: CloudWorkspaceConfig) {
  return putJson<CloudWorkspaceConfig>('/api/v1/settings/cloud-workspace', payload)
}

export function bootstrapCloudWorkspace(payload?: {
  account_id?: string | null
  pending_name?: string
  library_root_name?: string
  unrecognized_name?: string
  move_unrecognized_on_organize?: boolean
}) {
  return postJson<CloudWorkspaceConfig>('/api/v1/settings/cloud-workspace/bootstrap', payload ?? {})
}

// ---------- Built-in Web Cinema & 302 Playback DTOs & APIs ----------

export function libraryCoverUrl(libraryId: string, sha256?: string | null): string | null {
  return sha256 ? `/api/v1/libraries/${libraryId}/cover?v=${encodeURIComponent(sha256)}` : null
}

export function mediaImageUrl(sha256: string | null | undefined, width?: number): string | null {
  if (!sha256) return null
  return width ? `/api/v1/images/${sha256}?w=${width}` : `/api/v1/images/${sha256}`
}

export function formatDurationMs(ms: number | null | undefined): string {
  if (!ms || ms <= 0) return ''
  const totalSecs = Math.floor(ms / 1000)
  const hrs = Math.floor(totalSecs / 3600)
  const mins = Math.floor((totalSecs % 3600) / 60)
  const secs = totalSecs % 60
  if (hrs > 0) {
    return `${hrs}h ${mins}m`
  }
  if (mins > 0) {
    return `${mins}m ${secs}s`
  }
  return `${secs}s`
}

export function formatPlaybackClock(ms: number): string {
  const safeSecs = Math.max(0, Math.floor(ms / 1000))
  const hrs = Math.floor(safeSecs / 3600)
  const mins = Math.floor((safeSecs % 3600) / 60)
  const secs = safeSecs % 60
  const pad = (n: number) => String(n).padStart(2, '0')
  return hrs > 0 ? `${hrs}:${pad(mins)}:${pad(secs)}` : `${pad(mins)}:${pad(secs)}`
}

export interface CinemaItemCard extends MediaItemRecord {
  library_name: string
  file_count: number
  episode_count_indexed: number
  primary_file_id: string | null
  primary_duration_ms: number | null
  best_spec_tags: Partial<MediaSpecTags>
  probe_status: string | null
  resume_file_id: string | null
  resume_position_ms: number
  resume_duration_ms: number
  is_played: boolean
  is_favorite: boolean
  poster_thumbhash?: string
  backdrop_thumbhash?: string
}

/** A film series with the films of it in the library. */
export interface CollectionSummary {
  tmdb_id: number
  name: string
  item_count: number
  poster_path: string | null
  backdrop_path: string | null
  first_year: number | null
  last_year: number | null
  rating: number | null
}

export interface ContinueWatchingItem {
  media_item_id: string
  library_id: string
  media_kind: string
  title: string
  original_title: string | null
  release_year: number | null
  poster_path: string | null
  backdrop_path: string | null
  rating_tmdb: number | null
  media_file_id: string
  episode_id: string | null
  season_number: number | null
  episode_number: number | null
  episode_title: string | null
  still_path: string | null
  position_ms: number
  duration_ms: number
  is_played: boolean
  last_client: string
  updated_at: string
  thumbhash?: string
}

interface CinemaLibraryShelf {
  library_id: string
  name: string
  media_kind: string
  total_items: number
  items: CinemaItemCard[]
}

interface CinemaHomeResponse {
  hero_items: CinemaItemCard[]
  continue_watching: ContinueWatchingItem[]
  recently_added: CinemaItemCard[]
  favorites: CinemaItemCard[]
  libraries: CinemaLibraryShelf[]
  stats: {
    total_items: number
    movies: number
    series: number
    anime: number
  }
}

interface CinemaItemsResponse {
  items: CinemaItemCard[]
  total: number
}

interface CinemaCastMember {
  name: string
  character: string | null
  avatar_sha256: string | null
}

interface CinemaEpisodeView extends MediaEpisodeRecord {
  primary_file_id: string | null
  duration_ms: number | null
  position_ms: number
  is_played: boolean
  spec_tags: Partial<MediaSpecTags>
  probe_status: string | null
  still_thumbhash?: string
}

interface PlaybackProgressRecord {
  user_id: string
  media_file_id: string
  position_ms: number
  duration_ms: number
  is_played: boolean
  last_client: string
  updated_at: string
}

export interface CinemaItemDetailResponse {
  item: MediaItemRecord
  library_name: string
  genres: string[]
  tagline: string | null
  series_status: string | null
  cast: CinemaCastMember[]
  seasons: MediaSeasonRecord[]
  episodes: CinemaEpisodeView[]
  files: MediaFileRecord[]
  streams_by_file: Record<string, MediaStreamRecord[]>
  progress_by_file: Record<string, PlaybackProgressRecord>
  primary_file_id: string | null
  is_favorite: boolean
  poster_thumbhash?: string
  backdrop_thumbhash?: string
}

interface SkipMarkers {
  intro_start_ms: number | null
  intro_end_ms: number | null
  credits_start_ms: number | null
  credits_from_end_ms: number | null
}

export interface SkipRule {
  media_item_id: string
  season_number: number | null
  intro_start_ms: number
  intro_end_ms: number
  credits_ms: number
}

export function fetchSkipRules(itemId: string) {
  return request<SkipRule[]>(`/api/v1/cinema/items/${itemId}/skip-rules`)
}

export function saveSkipRule(
  itemId: string,
  payload: { season_number: number | null; intro_start_ms: number; intro_end_ms: number; credits_ms: number },
) {
  return putJson<SkipRule[]>(`/api/v1/cinema/items/${itemId}/skip-rules`, payload)
}

export interface PlaybackSubtitle {
  id: string
  label: string
  language: string | null
  format: string
  is_default: boolean
  url: string
}

export interface PlaybackSessionResponse {
  media_file_id: string
  media_item_id: string
  episode_id: string | null
  title: string
  file_name: string
  play_url: string
  expires_in_secs: number
  /** `drive_302`: the drive's own converted version, unless `?original=true` is asked for. */
  delivery_mode: 'p115_302' | 'drive_302' | 'cloud_drive' | 'local_range'
  size_bytes: number
  duration_ms: number | null
  spec_tags: Partial<MediaSpecTags>
  probe_status: string
  streams: MediaStreamRecord[]
  subtitles: PlaybackSubtitle[]
  skip: SkipMarkers | null
  resume_position_ms: number
  is_played: boolean
  browser_compat_warning: boolean
  browser_compat_hint: string | null
  /** `null` when the server cannot convert this file. */
  transcode: TranscodeOffer | null
}

export interface TranscodeOffer {
  hardware: boolean
  /** The viewer seems to be outside and has to agree first. */
  confirm: boolean
  tiers: { height: number; kbps: [number, number, number] }[]
}

export interface TranscodeRequest {
  start_ms: number
  height: number | null
  video_kbps: number | null
  max_fps: number | null
  audio_stream_index: number | null
  copy_codecs: string[]
  confirmed: boolean
  /** The server is close by: it may convert the whole film ahead. */
  near: boolean
}

export interface TranscodeSession {
  session_id: string
  playlist_url: string
  duration_ms: number
  mode: 'copy' | 'gpu' | 'gpu_cpu_tone' | 'software'
  width: number
  height: number
  video_kbps: number
}

export function fetchCinemaHome() {
  return request<CinemaHomeResponse>('/api/v1/cinema/home')
}

export function fetchCollections(params: { q?: string; offset: number; limit: number }) {
  return request<{ items: CollectionSummary[]; total: number }>(
    withQuery('/api/v1/cinema/collections', {
      offset: params.offset,
      limit: params.limit,
      q: params.q?.trim(),
    }),
  )
}

export function fetchCollection(tmdbId: string | number) {
  return request<{ collection: CollectionSummary; items: CinemaItemCard[] }>(`/api/v1/cinema/collections/${tmdbId}`)
}

export function fetchCinemaItems(params: {
  library_id?: string
  media_kind?: string
  q?: string
  sort?: 'updated' | 'rating' | 'year' | 'title' | 'created'
  offset?: number
  limit?: number
}) {
  return request<CinemaItemsResponse>(
    withQuery('/api/v1/cinema/items', {
      library_id: params.library_id,
      media_kind: params.media_kind,
      q: params.q?.trim(),
      sort: params.sort,
      offset: params.offset,
      limit: params.limit,
    }),
  )
}

/** How a title's files entered the library. */
export type IngestMode = 'share' | 'cloud' | 'local' | 'mixed'

export interface LibraryPreviewSummary {
  id: string
  name: string
  media_kind: string
  titles: number
  movies: number
  series: number
  episodes: number
  files: number
  size_bytes: number
  share_titles: number
  cloud_titles: number
  local_titles: number
  expired_titles: number
  cover_path: string | null
  cover_sha256: string | null
}

export interface LibraryPreviewItem {
  id: string
  library_id: string
  media_kind: string
  title: string
  original_title: string | null
  release_year: number | null
  poster_path: string | null
  backdrop_path: string | null
  rating_tmdb: number | null
  media_source: string
  media_external_id: string
  files: number
  share_files: number
  cloud_files: number
  local_files: number
  expired_files: number
  episodes: number
  seasons: number
  size_bytes: number
  added_at: string
  ingest: IngestMode
  best_spec_tags: Partial<Record<'resolution' | 'dynamic_range' | 'source' | 'video_codec', string | null>>
  /** Drive accounts the files are on. */
  account_ids: string[]
  /** Series only, once TMDB has been asked: episodes in the library against episodes aired. */
  progress: SeriesProgressSummary | null
}

interface SeriesProgressSummary {
  have: number
  aired: number
  total: number
  missing: number
  airing: boolean
  next_air_date: string | null
}

interface SeasonSubscription {
  id: string
  target_season: number
  state: string
}

export interface SeasonProgressRow {
  season_number: number
  total: number
  aired: number
  have: number
  missing: number[]
  subscription: SeasonSubscription | null
}

export interface SeriesProgressDetail {
  status: string | null
  airing: boolean
  next_season: number | null
  next_episode: number | null
  next_air_date: string | null
  fetched_at: string
  seasons: SeasonProgressRow[]
}

export interface LibraryPreviewPage {
  items: LibraryPreviewItem[]
  total: number
  page: number
  page_size: number
  /** Titles with a queued or running share → drive job. */
  converting: string[]
  /** Titles with a queued or running metadata refresh. */
  refreshing: string[]
  /** Titles whose Simplified Chinese subtitles are being filled in. */
  subtitling: string[]
  /** Titles queued for or undergoing deletion. */
  deleting: string[]
  /** A subtitle translation plugin is enabled. */
  subtitle_fill_ready: boolean
}

export function fetchLibraryPreviewLibraries() {
  return request<LibraryPreviewSummary[]>('/api/v1/library-preview/libraries')
}

export function fetchLibraryPreviewItems(params: {
  library_id?: string
  ingest?: string
  kind?: string
  q?: string
  sort?: string
  page?: number
  page_size?: number
}) {
  return request<LibraryPreviewPage>(
    withQuery('/api/v1/library-preview/items', {
      library_id: params.library_id,
      ingest: params.ingest,
      kind: params.kind,
      q: params.q?.trim(),
      sort: params.sort,
      page: params.page || undefined,
      page_size: params.page_size || undefined,
    }),
  )
}

/** Queues saving a share-ingested title's files into the 115 drive. */
export function saveShareToDrive(itemId: string) {
  return postJson<OutboxJobRecord>(`/api/v1/library-preview/items/${itemId}/save-share`)
}

/** Queues filling in a title's missing Simplified Chinese subtitles. */
export function fillItemSubtitles(itemId: string) {
  return postJson<OutboxJobRecord>(`/api/v1/library-preview/items/${itemId}/fill-subtitles`)
}

/** Queues fetching a title's metadata, poster and stills again. */
export function fetchSeriesProgress(itemId: string) {
  return request<SeriesProgressDetail>(`/api/v1/library-preview/items/${itemId}/progress`)
}

export interface LibraryPreviewEpisode {
  id: string
  /** 0 for specials. */
  season_number: number
  episode_number: number
  title: string | null
  /** Some of its files are read from a 115 share. */
  from_share: boolean
  /** None of its files could be probed: they are probably damaged. */
  unreadable: boolean
  /** Queued for or undergoing deletion. */
  deleting: boolean
}

/** Episodes of a series in the library, specials included. */
export function fetchLibraryPreviewEpisodes(itemId: string) {
  return request<LibraryPreviewEpisode[]>(`/api/v1/library-preview/items/${itemId}/episodes`)
}

/** Queues deleting one episode with every version of it. */
export function deleteLibraryPreviewEpisode(itemId: string, episodeId: string) {
  return postJson<OutboxJobRecord>(`/api/v1/library-preview/items/${itemId}/episodes/${episodeId}/delete`)
}

export function subscribeSeason(itemId: string, season: number) {
  return postJson<SeasonSubscription>(`/api/v1/library-preview/items/${itemId}/subscribe`, { season })
}

export function refreshItemMetadata(itemId: string) {
  return postJson<OutboxJobRecord>(`/api/v1/library-preview/items/${itemId}/refresh-metadata`)
}

/** Queues deleting one or more titles and their owned cloud/local/cache/database resources. */
export function deleteLibraryPreviewItems(itemIds: string[]) {
  return postJson<OutboxJobRecord>('/api/v1/library-preview/items/delete', { item_ids: itemIds })
}

export function fetchCinemaItemDetail(id: string) {
  return request<CinemaItemDetailResponse>(`/api/v1/cinema/items/${id}`)
}

/** Rotten Tomatoes critic score in percent; the first request for a work may take seconds. */
export function fetchItemRatings(id: string) {
  return request<{ tomatoes: number | null }>(`/api/v1/cinema/items/${id}/ratings`)
}

export function setCinemaFavorite(itemId: string, favorite: boolean) {
  return putJson<{ is_favorite: boolean }>(`/api/v1/cinema/items/${itemId}/favorite`, { favorite })
}

export function createPlaybackSession(mediaFileId: string) {
  return postJson<PlaybackSessionResponse>(`/api/v1/playback/${mediaFileId}/session`)
}

export function createTranscode(mediaFileId: string, payload: TranscodeRequest) {
  return postJson<TranscodeSession>(`/api/v1/playback/${mediaFileId}/transcode`, payload)
}

/** Frees the server at once; also works while the page is closing. */
export function closeTranscode(sessionId: string) {
  void fetch(`/api/v1/playback/transcode/${sessionId}`, {
    method: 'DELETE',
    credentials: 'same-origin',
    keepalive: true,
  }).catch(() => {})
}

export type DanmakuStatus = 'ready' | 'unmatched' | 'busy' | 'unavailable' | 'disabled'

export interface DanmakuComment {
  time_ms: number
  /** 1 scrolling, 4 bottom, 5 top, 6 reverse. */
  mode: number
  color: number
  text: string
}

interface DanmakuWindow {
  status: DanmakuStatus
  start_ms: number
  end_ms: number
  sources: string[]
  comments: DanmakuComment[]
}

export function fetchDanmaku(mediaFileId: string, startMs: number) {
  return request<DanmakuWindow>(
    `/api/v1/playback/${mediaFileId}/danmaku?start_ms=${Math.max(0, Math.floor(startMs))}`,
  )
}

export function reportPlaybackProgress(payload: {
  media_file_id: string
  position_ms: number
  duration_ms?: number
  is_played?: boolean
  stopped?: boolean
  paused?: boolean
}) {
  return putJson<PlaybackProgressRecord>('/api/v1/playback/progress', {
      ...payload,
      last_client: 'web',
    })
}

export function markMediaPlayed(
  mediaItemId: string,
  payload: { media_file_id?: string; is_played: boolean },
) {
  return postJson<{ updated_files: number; is_played: boolean }>(`/api/v1/playback/${mediaItemId}/played`, payload)
}

export type AiReasoningEffort = 'default' | 'none' | 'minimal' | 'low' | 'medium' | 'high'

interface AiRecognitionConfig {
  enabled: boolean
  base_url: string
  model: string
  reasoning_effort: AiReasoningEffort | string
  min_confidence: number
  timeout_secs: number
  auto_translate_metadata: boolean
  translate_cast_names: boolean
}

interface AiTranslateMediaReport {
  media_item_id: string
  model: string
  translated_title: boolean
  translated_overview: boolean
  translated_tagline: boolean
  translated_cast_count: number
  translated_season_count: number
  translated_episode_count: number
  message: string
}

interface AiSettingsResponse {
  config: AiRecognitionConfig
  api_key_configured: boolean
  reasoning_effort_options: string[]
}

interface AiModelsResponse {
  models: string[]
  base_url_used: string
}

interface AiTestResult {
  ok: boolean
  model: string
  reasoning_effort_applied: boolean
  latency_ms: number
  message: string
}

export interface AiLogSuggestion {
  matched: boolean
  tmdb_id: number | null
  media_kind: string | null
  title: string | null
  original_title: string | null
  release_year: number | null
  season: number | null
  episode: number | null
  confidence: number
  reason: string
  model: string
  candidates: [CandidateMatchItem, number][]
}

export function fetchAiSettings() {
  return request<AiSettingsResponse>('/api/v1/settings/ai-recognition')
}

export function updateAiSettings(
  payload: AiRecognitionConfig & { api_key?: string; clear_api_key?: boolean },
) {
  return putJson<AiSettingsResponse>('/api/v1/settings/ai-recognition', payload)
}

export function fetchAiModels(payload: { base_url?: string; api_key?: string }) {
  return postJson<AiModelsResponse>('/api/v1/settings/ai-recognition/models', payload)
}

export function testAiConnection(payload: {
  base_url?: string
  api_key?: string
  model?: string
  reasoning_effort?: string
}) {
  return postJson<AiTestResult>('/api/v1/settings/ai-recognition/test', payload)
}

export function aiIdentifyOrganizeLog(logId: string) {
  return postJson<AiLogSuggestion>(`/api/v1/organize/logs/${logId}/ai-identify`)
}

export function translateMediaItemWithAi(itemId: string, payload?: { force?: boolean }) {
  return postJson<AiTranslateMediaReport>(`/api/v1/media/${itemId}/ai-translate`, payload ?? {})
}

interface StrmSyncReport {
  strm_root_dir: string
  scanned_files: number
  written_strm: number
  written_nfo: number
  skipped: number
  sample_paths: string[]
}

export function downloadSubtitles() {
  return postJson<OutboxJobRecord>('/api/v1/media/download-subtitles')
}

export function syncStrmExports() {
  return postJson<StrmSyncReport>('/api/v1/media/sync-strm')
}

// ---------- Multi-User RBAC, Per-User 115 Playback, Durable Outbox & Live SSE ----------

export type UserRoleType = 'super_admin' | 'member' | 'guest'
export type PlaybackAccountPolicy = 'prefer' | 'strict'

export interface UserManagementItem extends SessionUserInfo {
  disabled: boolean
  created_at: string
  personal_p115_account_name: string | null
  playback_account_policy: PlaybackAccountPolicy
}

interface CreateUserRequest {
  username: string
  password: string
  role: UserRoleType
  allowed_library_ids: string[]
  max_content_rating?: string | null
  max_concurrent_streams: number
  personal_p115_acct_id?: string | null
  playback_account_policy: PlaybackAccountPolicy
  can_request: boolean
}

interface UpdateUserRequest {
  role?: UserRoleType
  allowed_library_ids?: string[]
  max_content_rating?: string | null
  max_concurrent_streams?: number
  personal_p115_acct_id?: string | null
  playback_account_policy?: PlaybackAccountPolicy
  can_request?: boolean
  disabled?: boolean
  new_password?: string
}

export function fetchUsers() {
  return request<UserManagementItem[]>('/api/v1/users')
}

export function createUser(payload: CreateUserRequest) {
  return postJson<UserManagementItem>('/api/v1/users', payload)
}

export function updateUser(id: string, payload: UpdateUserRequest) {
  return patchJson<UserManagementItem>(`/api/v1/users/${id}`, payload)
}

export function deleteUser(id: string) {
  return del<{ deleted: boolean }>(`/api/v1/users/${id}`)
}

/** Where a running task is: `done` of `total` items (`total` 0 while still collecting). */
export interface TaskProgress {
  done: number
  total: number
  current: string | null
}

export interface OutboxJobRecord {
  id: string
  topic: string
  dedupe_key: string | null
  payload: Record<string, unknown>
  result_summary: Record<string, unknown> | null
  progress: TaskProgress | null
  status: 'pending' | 'running' | 'succeeded' | 'failed_retry' | 'needs_manual_fix' | 'dead_letter' | 'cancelled'
  cancel_requested?: boolean
  attempts: number
  max_attempts: number
  run_after: string
  locked_by: string | null
  last_error: string | null
  /** Parked by a restart until someone decides: it was running, or still waiting. */
  restart_hold: RestartHold | null
  created_at: string
  updated_at: string
}

export type RestartHold = 'current' | 'queued'

interface OutboxQueueStats {
  pending: number
  running: number
  succeeded: number
  failed_retry: number
  needs_manual_fix: number
  dead_letter: number
  cancelled: number
}

export interface OutboxListResponse {
  jobs: OutboxJobRecord[]
  total: number
  page: number
  page_size: number
  stats: OutboxQueueStats
  restart_hold: { current: OutboxJobRecord[]; queued: number }
  cache_mode: 'tiered' | 'lite'
  valkey_connected: boolean
}

export function fetchOutboxJobs(params: {
  topic?: string
  status?: string
  page?: number
  pageSize?: number
}) {
  return request<OutboxListResponse>(
    withQuery('/api/v1/outbox/jobs', {
      topic: params.topic,
      status: params.status,
      page: params.page,
      page_size: params.pageSize,
    }),
  )
}

export function fetchOutboxJob(id: string) {
  return request<OutboxJobRecord>(`/api/v1/outbox/jobs/${id}`)
}

/** Finished task statuses that may be deleted; queued, running and retrying ones stay. */
export const OUTBOX_DELETABLE_STATUSES = ['succeeded', 'needs_manual_fix', 'dead_letter', 'cancelled']

export function deleteOutboxJobs(ids: string[]) {
  return postJson<DeleteRecordsResult>('/api/v1/outbox/jobs/batch/delete', { ids })
}

export function cleanupOutboxJobs(body: CleanupRecordsRequest) {
  return postJson<CleanupRecordsResult>('/api/v1/outbox/jobs/cleanup', body)
}

export function cancelOutboxJob(id: string) {
  return postJson<OutboxJobRecord>(`/api/v1/outbox/jobs/${id}/cancel`)
}

/** Continues or cancels the jobs a restart parked. */
export function resolveRestartHold(jobs: RestartHold, resume: boolean) {
  return postJson<{ affected: number }>('/api/v1/outbox/restart-hold', { jobs, resume })
}

export function retryOutboxJob(id: string) {
  return postJson<OutboxJobRecord>(`/api/v1/outbox/jobs/${id}/retry`)
}

interface ServerEventHandlers {
  onConnected?: (payload: { valkey_connected?: boolean }) => void
  onOutboxUpdated?: (job: OutboxJobRecord) => void
  onOutboxProgress?: (event: { id: string; progress: TaskProgress }) => void
  onOutboxStats?: (stats: OutboxQueueStats) => void
  onOrganizeUpdated?: () => void
  onAcquisitionUpdated?: () => void
  onSubscriptionUpdated?: () => void
  onRequestUpdated?: () => void
  onUserUpdated?: () => void
  onThemeUpdated?: () => void
  onBadgesUpdated?: () => void
  onWorkflowRun?: (event: WorkflowRunEvent) => void
  onWorkflowProgress?: (event: WorkflowProgressEvent) => void
  onAssistantMessage?: (message: AssistantMessage) => void
  onAssistantSession?: (session: AssistantSession) => void
  onAssistantSessionsDeleted?: (ids: string[]) => void
  onAssistantTurn?: (event: { session_id: string; running: boolean }) => void
  onResync?: () => void
  onError?: () => void
}

export function subscribeServerEvents(handlers: ServerEventHandlers): () => void {
  const source = new EventSource('/api/v1/events', { withCredentials: true })

  const parseJson = (ev: Event): unknown => {
    const raw = (ev as MessageEvent<string>).data
    if (!raw) return null
    try {
      return JSON.parse(raw) as unknown
    } catch {
      return null
    }
  }

  source.addEventListener('connected', (ev) => {
    const parsed = parseJson(ev)
    if (parsed && typeof parsed === 'object') {
      handlers.onConnected?.(parsed as { valkey_connected?: boolean })
    } else {
      handlers.onConnected?.({})
    }
  })

  source.addEventListener('outbox.job.updated', (ev) => {
    const parsed = parseJson(ev)
    if (parsed && typeof parsed === 'object') {
      handlers.onOutboxUpdated?.(parsed as OutboxJobRecord)
    }
  })

  source.addEventListener('outbox.job.progress', (ev) => {
    const parsed = parseJson(ev)
    if (parsed && typeof parsed === 'object') {
      handlers.onOutboxProgress?.(parsed as { id: string; progress: TaskProgress })
    }
  })

  source.addEventListener('outbox.queue.stats', (ev) => {
    const parsed = parseJson(ev)
    if (parsed && typeof parsed === 'object') {
      handlers.onOutboxStats?.(parsed as OutboxQueueStats)
    }
  })

  source.addEventListener('organize.item.updated', () => {
    handlers.onOrganizeUpdated?.()
  })
  source.addEventListener('acquisition.updated', () => handlers.onAcquisitionUpdated?.())
  source.addEventListener('subscription.updated', () => handlers.onSubscriptionUpdated?.())
  for (const event of ['request.created', 'request.updated']) {
    source.addEventListener(event, () => handlers.onRequestUpdated?.())
  }

  source.addEventListener('theme.updated', () => handlers.onThemeUpdated?.())
  source.addEventListener('badges.updated', () => handlers.onBadgesUpdated?.())
  source.addEventListener('user.updated', () => {
    handlers.onUserUpdated?.()
  })

  source.addEventListener('workflow.run.updated', (ev) => {
    const parsed = parseJson(ev)
    if (parsed && typeof parsed === 'object') {
      handlers.onWorkflowRun?.(parsed as WorkflowRunEvent)
    }
  })

  source.addEventListener('workflow.run.progress', (ev) => {
    const parsed = parseJson(ev)
    if (parsed && typeof parsed === 'object') handlers.onWorkflowProgress?.(parsed as WorkflowProgressEvent)
  })

  source.addEventListener('assistant.message', (ev) => {
    const parsed = parseJson(ev)
    if (parsed && typeof parsed === 'object') handlers.onAssistantMessage?.(parsed as AssistantMessage)
  })
  source.addEventListener('assistant.session', (ev) => {
    const parsed = parseJson(ev)
    if (parsed && typeof parsed === 'object') handlers.onAssistantSession?.(parsed as AssistantSession)
  })
  source.addEventListener('assistant.session.deleted', (ev) => {
    const parsed = parseJson(ev) as { ids?: string[] } | null
    if (parsed?.ids) handlers.onAssistantSessionsDeleted?.(parsed.ids)
  })
  source.addEventListener('assistant.turn', (ev) => {
    const parsed = parseJson(ev)
    if (parsed && typeof parsed === 'object') {
      handlers.onAssistantTurn?.(parsed as { session_id: string; running: boolean })
    }
  })

  source.addEventListener('resync', () => {
    handlers.onResync?.()
  })

  source.onerror = () => {
    handlers.onError?.()
  }

  return () => {
    source.close()
  }
}

// ---------- Assistant ----------

export interface AssistantSession {
  id: string
  title: string
  created_at: string
  updated_at: string
  running: boolean
}

interface AssistantButton {
  label: string
  consumes: boolean
  used: boolean
}

export interface AssistantCard {
  kind: string
  title: string
  original_title: string | null
  year: number | null
  tmdb_id: string | null
  rating: number | null
  genres: string[]
  episodes: string | null
  quality: string[]
  ingest: string | null
  overview: string | null
  image_url: string | null
  image_id: string | null
  library: string | null
}

export interface AssistantMessage {
  id: string
  session_id: string
  role: 'user' | 'assistant'
  format: 'plain' | 'html' | 'markdown'
  content: string
  card: AssistantCard | null
  buttons: AssistantButton[][]
  meta: { read?: string[]; label?: string } | null
  status: 'done' | 'streaming' | 'error'
  created_at: string
}

export interface AssistantMessagesPage {
  messages: AssistantMessage[]
  has_more: boolean
}

export interface AssistantSettings {
  retention_days: number
  max_sessions: number
  max_messages: number
}

interface AssistantState {
  ai_model: string | null
  settings: AssistantSettings
  usage: { sessions: number; messages: number; bytes: number }
}

export function fetchAssistantState() {
  return request<AssistantState>('/api/v1/assistant/state')
}

export function updateAssistantSettings(settings: AssistantSettings) {
  return putJson<AssistantState>('/api/v1/assistant/settings', settings)
}

export function listAssistantSessions() {
  return request<AssistantSession[]>('/api/v1/assistant/sessions')
}

export function createAssistantSession(title = '') {
  return postJson<AssistantSession>('/api/v1/assistant/sessions', { title })
}

export function renameAssistantSession(id: string, title: string) {
  return patchJson<AssistantSession>(`/api/v1/assistant/sessions/${id}`, { title })
}

export function deleteAssistantSession(id: string) {
  return del<{ deleted: boolean }>(`/api/v1/assistant/sessions/${id}`)
}

export function listAssistantMessages(id: string, before?: string) {
  const q = before ? `?before=${encodeURIComponent(before)}` : ''
  return request<AssistantMessagesPage>(`/api/v1/assistant/sessions/${id}/messages${q}`)
}

export function sendAssistantMessage(id: string, text: string) {
  return postJson<AssistantMessage>(`/api/v1/assistant/sessions/${id}/messages`, { text })
}

export function pressAssistantButton(sessionId: string, messageId: string, index: number) {
  return postJson<{ started: boolean }>(`/api/v1/assistant/sessions/${sessionId}/messages/${messageId}/press`, { index })
}

export function stopAssistantTurn(id: string) {
  return postJson<{ stopped: boolean }>(`/api/v1/assistant/sessions/${id}/stop`)
}

// ---------- Discovery, Subscriptions, Media Requests & Plugin Center ----------

export interface DiscoverChartItem {
  tmdb_id: number
  media_kind: string
  title: string
  original_title: string | null
  release_year: number | null
  overview: string | null
  poster_path: string | null
  poster_url: string | null
  backdrop_url: string | null
  rating_tmdb: number | null
  genre_ids: number[]
  popularity: number | null
  rank: number | null
  bangumi_id: number | null
  rating_bangumi: number | null
  external_url?: string | null
  /** Still being looked up on TMDb; the next request may bring its details. */
  matching: boolean
  in_library: boolean
  media_item_id: string | null
  subscribed: boolean
  subscription_id: string | null
  /** The viewer has an open request for it, and for which seasons. */
  requested: boolean
  requested_seasons: number[]
}

interface DiscoverChartsResponse {
  tmdb_configured: boolean
  chart: string
  page: number
  items: DiscoverChartItem[]
  message: string | null
  next_cursor?: string | null
}

interface BrowseCategory {
  id: string
  name: string
  description?: string
  /** Which site the chart is from, when the plugin covers several. */
  group?: string
}

export interface BrowseSource {
  instance_id: string
  name: string
  plugin_id: string
  categories: BrowseCategory[]
}

export function fetchBrowseSources() {
  return request<{ sources: BrowseSource[] }>('/api/v1/discover/browse-sources')
}

export interface SubscriptionRecord {
  id: string
  user_id: string
  media_source: string
  media_external_id: string
  media_kind: string
  title: string
  original_title: string | null
  release_year: number | null
  poster_path: string | null
  overview: string | null
  state: string
  washing_preset_ref: string | null
  target_season: number | null
  missing_episodes: number[]
  last_search_at: string | null
  last_search_note: string | null
  created_at: string
  updated_at: string
}

export type SubscriptionView = SubscriptionRecord & { poster_url: string | null }

export type RequestStatus = 'pending' | 'approved' | 'rejected' | 'fulfilled'

/** A request for a film or one season. What fetches it is only told to administrators. */
export interface MediaRequest {
  id: string
  requester_id: string
  requester_username: string
  media_source: string
  media_external_id: string
  media_kind: string
  title: string
  original_title: string | null
  release_year: number | null
  poster_url: string | null
  /** `null` for a film. */
  season: number | null
  note: string | null
  reply: string | null
  status: RequestStatus
  activity: string | null
  subscription_id: string | null
  search_note: string | null
  media_item_id: string | null
  /** On the whole title, by channel. */
  spent: { channel: string; unit: string; points: number }[]
  created_at: string
  updated_at: string
}

interface DiscoverChartsParams {
  cursor?: string
  chart?: string
  q?: string
  page?: number
  kind?: string
  genre?: string
  region?: string
  year?: string
  sort?: string
}

export function fetchDiscoverCharts(params: DiscoverChartsParams) {
  return request<DiscoverChartsResponse>(
    withQuery('/api/v1/discover/charts', {
      chart: params.chart,
      cursor: params.cursor,
      q: params.q?.trim(),
      page: params.page,
      kind: params.kind,
      genre: params.genre,
      region: params.region,
      year: params.year,
      sort: params.sort,
    }),
  )
}

interface PagedList<T> {
  items: T[]
  total: number
  page: number
  page_size: number
}

export function fetchSubscriptions(page: number, pageSize: number) {
  return request<PagedList<SubscriptionView>>(`/api/v1/subscriptions?page=${page}&page_size=${pageSize}`)
}

export type CalendarEpisodeStatus = 'in_library' | 'missing' | 'upcoming'

export interface CalendarEntry {
  date: string
  subscription_id: string
  tmdb_id: string
  media_kind: string
  title: string
  poster_path: string | null
  season_number: number
  episode_number: number
  episode_name: string | null
  status: CalendarEpisodeStatus
}

export interface SubscriptionCalendar {
  from: string
  to: string
  today: string
  tmdb_configured: boolean
  entries: CalendarEntry[]
}

export function fetchSubscriptionCalendar(from: string, to: string) {
  return request<SubscriptionCalendar>(
    `/api/v1/subscriptions/calendar?from=${encodeURIComponent(from)}&to=${encodeURIComponent(to)}`,
  )
}

export function createSubscription(payload: {
  tmdb_id: number
  media_kind: string
  title: string
  original_title?: string | null
  release_year?: number | null
  poster_path?: string | null
  overview?: string | null
  target_season?: number | null
}) {
  return postJson<{ created: boolean; subscription: SubscriptionRecord }>('/api/v1/subscriptions', payload)
}

export function refreshSubscription(id: string) {
  return postJson<SubscriptionRecord>(`/api/v1/subscriptions/${id}/refresh`)
}

export interface AcquisitionRecord {
  id: string
  subscription_id: string | null
  subscription_title: string | null
  season: number | null
  episodes: number[]
  release_name: string
  size_bytes: number | null
  info_hash: string | null
  score: number | null
  source: string | null
  downloader_plugin_id: string
  status: 'downloading' | 'done' | 'failed'
  progress: number
  error: string | null
  created_at: string
  updated_at: string
  finished_at: string | null
}

interface AcquireReport {
  checked: number
  searched: number
  submitted: number
  failed: number
  skipped: string | null
  note: string | null
}

/** A search plugin and how automatic downloads use it; limits of 0 take only free and unlocked releases. */
export interface ChannelConfig {
  slug: string
  enabled: boolean
  per_release: number
  per_day: number
  /** On one film or series altogether; `null` is unlimited. */
  per_title: number | null
  /** What the site calls its points. */
  unit: string
}

export interface ResourceChannel extends ChannelConfig {
  instance_id: string
  name: string
  /** Spent within the last 24 hours. */
  spent: number
}

/** Preferred channels first. */
export function fetchResourceChannels() {
  return request<ResourceChannel[]>('/api/v1/acquisitions/channels')
}

export function updateResourceChannels(channels: ChannelConfig[]) {
  return putJson<ResourceChannel[]>('/api/v1/acquisitions/channels', { channels })
}

export interface UpgradeOffer {
  instance_id: string
  channel: string
  candidate: ResourceCandidate
  score: number
  held_score: number | null
  new_episodes: number[]
  better_episodes: number[]
  cost: number
  unit: string
}

export interface UpgradeCheck {
  seasons: number[]
  season: number | null
  offers: UpgradeOffer[]
  found: number
  note: string | null
}

/** Looks for new episodes and better versions of a title in the library; fetches nothing. */
export function checkUpgrades(itemId: string, season: number | null) {
  return postJson<UpgradeCheck>(`/api/v1/library-preview/items/${itemId}/upgrades`, { season })
}

export function takeUpgrade(itemId: string, season: number | null, offer: UpgradeOffer) {
  return postJson<null>(`/api/v1/library-preview/items/${itemId}/upgrades/take`, {
    season,
    instance_id: offer.instance_id,
    candidate: offer.candidate,
    cost: offer.cost,
  })
}

export function fetchAcquisitions(subscriptionId?: string) {
  return request<AcquisitionRecord[]>(
    withQuery('/api/v1/acquisitions', { limit: 200, subscription_id: subscriptionId }),
  )
}

export function acquireSubscription(id: string) {
  return postJson<AcquireReport>(`/api/v1/subscriptions/${id}/acquire`)
}

export function deleteSubscription(id: string) {
  return del<{ deleted: boolean }>(`/api/v1/subscriptions/${id}`)
}

type RequestCounts = Record<RequestStatus | 'total', number>

/** Everybody's for administrators, else one's own. */
export function fetchMediaRequests(q: { page: number; pageSize: number; status?: RequestStatus }) {
  return request<PagedList<MediaRequest> & { counts: RequestCounts }>(
    withQuery('/api/v1/requests', { page: q.page, page_size: q.pageSize, status: q.status }),
  )
}

export function createMediaRequest(payload: {
  tmdb_id: number
  media_kind: string
  seasons: number[]
  note: string | null
  /** Whom an administrator files it for. */
  requester_id?: string
}) {
  return postJson<MediaRequest[]>('/api/v1/requests', payload)
}

export function editMediaRequest(id: string, payload: { season?: number; note?: string | null; reply?: string | null }) {
  return patchJson<MediaRequest>(`/api/v1/requests/${id}`, payload)
}

export function deleteMediaRequest(id: string) {
  return del<{ deleted: boolean }>(`/api/v1/requests/${id}`)
}

/** Subscribes to it, which searches the channels and spends their points within the limits. */
export function approveMediaRequest(id: string) {
  return postJson<MediaRequest>(`/api/v1/requests/${id}/approve`)
}

export function decideMediaRequest(id: string, status: 'rejected' | 'pending' | 'fulfilled', reply: string | null) {
  return postJson<MediaRequest>(`/api/v1/requests/${id}/status`, { status, reply })
}

/** What a pasted text links to, and which account reads the share. */
export function fetchRequestLinkSource(link: string) {
  return postJson<{ kind: 'share'; account_id: string; direct: boolean } | { kind: 'download'; count: number }>(
    '/api/v1/requests/link-source',
    { link },
  )
}

export function sendRequestLink(
  id: string,
  payload: { link: string; receive_code?: string; direct?: boolean; cid?: string; dir_name?: string; file_ids?: string[] },
) {
  return postJson<MediaRequest>(`/api/v1/requests/${id}/link`, payload)
}

export function fetchRequestSeasons(tmdbId: number) {
  return request<{ season: number; episodes: number; held: number }[]>(`/api/v1/requests/seasons/${tmdbId}`)
}

export interface PluginPackageRecord {
  id: string
  plugin_id: string
  version: string
  api_version: string
  runtime: string
  capabilities: string[]
  manifest: Record<string, unknown>
  sha256_hex: string
  ed25519_sig_status: string
  approved_domains: string[]
  artifact_path: string
  installed_at: string
}

export interface PluginInstanceRecord {
  id: string
  package_id: string
  instance_slug: string
  display_name: string
  priority: number
  config_json: Record<string, unknown>
  enabled: boolean
  plugin_id: string
  package_version: string
  runtime: string
  capabilities: string[]
  approved_domains: string[]
  ed25519_sig_status: string
  artifact_path: string
  manifest: Record<string, unknown>
  created_at: string
  updated_at: string
  last_ok_at: string | null
  last_error: string | null
  last_error_at: string | null
}

export type PluginGroupMode = 'status' | 'capability' | 'custom'

interface PluginLayoutGroup {
  name: string
  instance_ids: string[]
}

export interface PluginPageLayout {
  group_mode: PluginGroupMode
  order: string[]
  groups: PluginLayoutGroup[]
}

export interface PluginsOverviewResponse {
  layout: PluginPageLayout
  packages: PluginPackageRecord[]
  instances: PluginInstanceRecord[]
  /** Instance id → names of secrets that have a value. */
  secrets_set: Record<string, string[]>
  runtime_info: {
    engine: string
    memory_limit_mib: number
    fuel_limit: number
    capabilities_catalog: { id: string; label: string }[]
  }
}

export function fetchPlugins() {
  return request<PluginsOverviewResponse>('/api/v1/plugins')
}

export function updatePluginLayout(layout: PluginPageLayout) {
  return putJson<PluginPageLayout>('/api/v1/plugins/layout', layout)
}

export function bootstrapSamplePlugins() {
  return postJson<PluginsOverviewResponse>('/api/v1/plugins/bootstrap-samples')
}

export function createPluginClone(
  packageId: string,
  payload: { display_name: string; instance_slug?: string; config_json?: Record<string, unknown> },
) {
  return postJson<PluginInstanceRecord>(`/api/v1/plugins/${packageId}/clones`, payload)
}

export function updatePluginInstance(
  id: string,
  payload: {
    display_name?: string
    enabled?: boolean
    config_json?: Record<string, unknown>
    /** Non-empty string sets, null clears; absent keys are kept. */
    secrets?: Record<string, string | null>
  },
) {
  return patchJson<PluginInstanceRecord>(`/api/v1/plugins/instances/${id}`, payload)
}

export function deletePluginInstance(id: string) {
  return del<{ deleted: boolean }>(`/api/v1/plugins/instances/${id}`)
}

export function runPluginAction(id: string, actionId: string, payload?: unknown) {
  return postJson<{ message: string }>(`/api/v1/plugins/instances/${id}/actions/${encodeURIComponent(actionId)}`, { payload: payload ?? null })
}

// ---------- Plugin market ----------

interface PluginRepositoryView {
  id: string
  name: string
  index_url: string
  is_official: boolean
  plugin_count: number
  last_synced_at: string | null
  last_error: string | null
}

interface MarketPermissions {
  http_domains?: string[]
  config_domains?: string[]
  secrets?: string[]
  library?: string[]
}

export interface MarketPlugin {
  repository_id: string
  repository_name: string
  official_repository: boolean
  id: string
  name: string
  version: string
  description: string | null
  author: string | null
  license: string | null
  homepage: string | null
  capabilities: string[]
  permissions: MarketPermissions
  size: number | null
  installed_version: string | null
  installed_package_id: string | null
  update_available: boolean
  incompatible: string | null
}

export interface PluginMarketResponse {
  repositories: PluginRepositoryView[]
  plugins: MarketPlugin[]
}

export function fetchPluginMarket() {
  return request<PluginMarketResponse>('/api/v1/plugins/market')
}

export function syncPluginRepositories() {
  return postJson<PluginMarketResponse>('/api/v1/plugins/repositories/sync')
}

export function addPluginRepository(url: string) {
  return postJson<PluginMarketResponse>('/api/v1/plugins/repositories', { url })
}

export function deletePluginRepository(id: string) {
  return del<PluginMarketResponse>(`/api/v1/plugins/repositories/${id}`)
}

export function installMarketPlugin(repositoryId: string, pluginId: string) {
  return postJson<{ message: string }>('/api/v1/plugins/market/install', { repository_id: repositoryId, plugin_id: pluginId })
}

/** What removing a plugin drive clears from the library; `null` for plugins without a drive. */
export function fetchPluginDriveFootprint(instanceId: string) {
  return request<{ files: number; titles: number } | null>(`/api/v1/plugins/instances/${instanceId}/drive`)
}

export function uninstallPluginPackage(packageId: string) {
  return del<{ uninstalled: boolean }>(`/api/v1/plugins/packages/${packageId}`)
}

// ---------- Workflows (FR-06) & Doctor ----------

export type NodeCategory = 'trigger' | 'control' | 'storage' | 'media' | 'delivery' | 'notify' | 'plugin'

export interface SduiField {
  key: string
  label: string
  kind: 'select' | 'number' | 'time' | 'weekday' | 'library' | 'notifier' | 'task_plugin' | 'toggle'
  default?: string | number | boolean
  options?: { value: string; label: string }[]
  min?: number
  max?: number
  step?: number
  unit?: string
  visible_when?: { key: string; in: string[] }
}

export interface NodeDescriptor {
  node_type: string
  display_name: string
  description: string
  category: NodeCategory
  inputs: { name: string; label: string; required: boolean }[]
  outputs: { name: string; label: string }[]
  branches: { id: string; label: string }[]
  config_sdui_schema: { fields: SduiField[] }
}

export interface GraphNodeJson {
  id: string
  type: string
  label: string
  position: { x: number; y: number }
  enabled?: boolean
  config: Record<string, unknown>
  retry_policy?: { max_attempts: number; backoff_base_sec: number }
  on_error_mode?: 'fail_item' | 'continue' | 'route_error_edge'
}

export interface GraphEdgeJson {
  id: string
  source: string
  source_port: string
  target: string
  target_port: string
  condition: string
}

export interface GraphJson {
  schema_version: string
  viewport?: { x: number; y: number; zoom: number }
  variables?: Record<string, unknown>
  nodes: GraphNodeJson[]
  edges: GraphEdgeJson[]
}

type WorkflowRunStatus = 'pending' | 'running' | 'succeeded' | 'failed' | 'cancelled'

export interface WorkflowRunProgress extends TaskProgress {
  step_index: number
  step_total: number
  node_id: string
  node_label: string
  node_type: string
  succeeded?: number | null
  failed?: number | null
}

interface WorkflowProgressEvent {
  run_id: string
  workflow_id: string
  progress: WorkflowRunProgress
}

export interface WorkflowRun {
  id: string
  workflow_id: string
  status: WorkflowRunStatus
  trigger_kind: string
  progress?: WorkflowRunProgress | null
  summary: string | null
  cancel_requested: boolean
  started_at: string
  finished_at: string | null
}

export interface WorkflowView {
  id: string
  slug: string | null
  name: string
  description: string | null
  enabled: boolean
  is_system_template: boolean
  graph_json: GraphJson
  current_revision: number
  updated_at: string
  trigger_summary: string
  next_run_at: string | null
  last_run: WorkflowRun | null
}

export interface GraphIssue {
  node_id: string | null
  edge_id: string | null
  message: string
}

interface NodeExecution {
  id: string
  node_id: string
  node_type: string
  status: 'succeeded' | 'failed_fatal' | 'skipped' | 'cancelled' | string
  attempts: number
  outputs_json: { summary?: string } & Record<string, unknown>
  active_branch: string | null
  error_message: string | null
  duration_ms: number | null
  progress?: WorkflowRunProgress | null
}

export interface WorkflowRunDetail {
  run: WorkflowRun
  graph: GraphJson
  nodes: NodeExecution[]
  logs: { id: number; level: string; message: string; created_at: string }[]
}

interface WorkflowRunEvent {
  run_id: string
  workflow_id: string
  status: WorkflowRunStatus
}

export function fetchNodeCatalog() {
  return request<NodeDescriptor[]>('/api/v1/workflows/nodes')
}

export function fetchWorkflows() {
  return request<WorkflowView[]>('/api/v1/workflows')
}

export function fetchWorkflow(id: string) {
  return request<WorkflowView>(`/api/v1/workflows/${id}`)
}

export function createWorkflow(name: string) {
  return postJson<WorkflowView>('/api/v1/workflows', { name })
}

export function saveWorkflow(id: string, body: { name: string; description?: string | null; graph: GraphJson }) {
  return putJson<{ workflow: WorkflowView | null; issues: GraphIssue[] }>(`/api/v1/workflows/${id}`, body)
}

export function setWorkflowEnabled(id: string, enabled: boolean) {
  return patchJson<WorkflowView>(`/api/v1/workflows/${id}/enabled`, { enabled })
}

export function deleteWorkflow(id: string) {
  return del<{ deleted: boolean }>(`/api/v1/workflows/${id}`)
}

export function runWorkflow(id: string) {
  return postJson<WorkflowRun>(`/api/v1/workflows/${id}/run`)
}

export function fetchWorkflowRuns(id: string, page: number, pageSize = 10) {
  return request<{ items: WorkflowRun[]; total: number; page: number; page_size: number }>(
    `/api/v1/workflows/${id}/runs?page=${page}&page_size=${pageSize}`,
  )
}

export interface WorkflowRunWithWorkflow extends WorkflowRun {
  workflow_name: string
  is_system_template: boolean
}

type WorkflowRunStats = Record<WorkflowRunStatus, number>

export interface WorkflowRunsGlobalPage {
  items: WorkflowRunWithWorkflow[]
  total: number
  page: number
  page_size: number
  stats: WorkflowRunStats
}

export function fetchAllWorkflowRuns({ status, workflowId, page = 1, pageSize = 20 }: {
  status?: string; workflowId?: string; page?: number; pageSize?: number
} = {}) {
  return request<WorkflowRunsGlobalPage>(
    withQuery('/api/v1/workflows/runs', { page, page_size: pageSize, status, workflow_id: workflowId }),
  )
}

export function deleteWorkflowRuns(ids: string[]) {
  return postJson<{ deleted: number; skipped: number }>('/api/v1/workflows/runs/batch/delete', { ids })
}

export function cleanupWorkflowRuns(body: CleanupRecordsRequest) {
  return postJson<CleanupRecordsResult>('/api/v1/workflows/runs/cleanup', body)
}

export function fetchWorkflowRun(runId: string) {
  return request<WorkflowRunDetail>(`/api/v1/workflows/runs/${runId}`)
}

export function cancelWorkflowRun(runId: string) {
  return postJson<{ cancel_requested: boolean }>(`/api/v1/workflows/runs/${runId}/cancel`)
}

export interface DoctorCheck {
  id: string
  title: string
  status: 'ok' | 'warn' | 'error'
  detail: string
  hint: string | null
  link: string | null
}

interface DoctorReport {
  checked_at: string
  ok: number
  warn: number
  error: number
  checks: DoctorCheck[]
}

export function fetchDoctor() {
  return request<DoctorReport>('/api/v1/doctor')
}

export type CleanupKind =
  | 'duplicate_files'
  | 'unplayable_files'
  | 'empty_works'
  | 'duplicate_logs'
  | 'stale_logs'
  | 'share_leftovers'
  | 'unused_nodes'
  | 'subtitle_texts'
  | 'unused_images'
  | 'unused_probes'
  | 'expired_sessions'

export interface CleanupCount {
  kind: CleanupKind
  /** Removing it loses something that may still be wanted. */
  needs_review: boolean
  count: number
  samples: string[]
}

export function fetchDatabaseCleanup() {
  return request<CleanupCount[]>('/api/v1/doctor/cleanup')
}

export function startDatabaseCleanup(kinds: CleanupKind[]) {
  return postJson<OutboxJobRecord>('/api/v1/doctor/cleanup', { kinds })
}


export interface PluginThemeSpec {
  button_style: 'default' | 'anime' | 'cyber' | 'minimal'
  tokens: Record<string, string>
  light_tokens: Record<string, string>
  dark_tokens: Record<string, string>
  wallpaper: { url: string; opacity: number; blur_px: number; position: string; overlay_light: string | null; overlay_dark: string | null } | null
  glass: { blur_px: number; saturate_pct: number; surface_blur_px: number } | null
}

interface ActiveThemeResponse { active: boolean; theme: PluginThemeSpec | null }
export const activeThemeKey = ['active-theme'] as const
export const fetchActiveTheme = () => request<ActiveThemeResponse>('/api/v1/theme/active')

export interface PluginBadgeEntry {
  label: string
  group: string
  image_url?: string | null
  bg_color?: string | null
  text_color?: string | null
  border_color?: string | null
}

export interface PluginBadgesSpec {
  pack_name: string
  size: 'compact' | 'medium' | 'large'
  probed_only: boolean
  show_on_cards: boolean
  show_on_hero: boolean
  show_on_episodes: boolean
  show_on_player: boolean
  badges: Record<string, PluginBadgeEntry>
}

interface ActiveBadgesResponse {
  active: boolean
  badges: PluginBadgesSpec | null
}

export const activeBadgesKey = ['active-badges'] as const
export const fetchActiveBadges = () => request<ActiveBadgesResponse>('/api/v1/badges/active')

interface DanmakuClientEndpoint { path_prefix: string; emby_raw_pattern: string }
export const fetchDanmakuClientEndpoint = () => request<DanmakuClientEndpoint>('/api/v1/danmaku/client-endpoint')
export const rotateDanmakuClientToken = () => postJson<DanmakuClientEndpoint>('/api/v1/danmaku/client-endpoint/rotate')

// ---------- Configuration backup export & import ----------

export type BackupCategory =
  | 'system_settings'
  | 'storage_accounts'
  | 'libraries'
  | 'presets_and_rules'
  | 'plugins'
  | 'workflows'
  | 'subscriptions'

export type BackupImportMode = 'merge' | 'overwrite'

export interface BackupCounts {
  system_settings: number
  storage_accounts: number
  libraries: number
  presets: number
  recognition_rules: number
  plugin_repositories: number
  plugin_instances: number
  workflows: number
  subscriptions: number
  secrets: number
}

export interface BackupCategoryPreview {
  category: BackupCategory
  backup_count: number
  existing_count: number
  conflict_count: number
  secret_count: number
}

export interface BackupPreviewResponse {
  locked: boolean
  encrypted: boolean
  meridian_version: string
  exported_at: string
  includes_secrets: boolean
  secret_count: number
  categories: BackupCategoryPreview[]
  missing_plugins: { plugin_id: string; display_name: string }[]
}

export interface BackupImportReport {
  inserted: number
  updated: number
  skipped: number
  secrets_restored: number
  plugins_installed: string[]
  warnings: string[]
}

export const fetchBackupSummary = () => request<BackupCounts>('/api/v1/system/config-backup/summary')

export const exportConfigBackup = (payload: {
  categories: BackupCategory[]
  include_secrets: boolean
  passphrase?: string | null
}) => postJson<Record<string, unknown>>('/api/v1/system/config-backup/export', payload)

export const previewConfigBackup = (payload: {
  backup: Record<string, unknown>
  passphrase?: string | null
}) => postJson<BackupPreviewResponse>('/api/v1/system/config-backup/preview', payload)

export const importConfigBackup = (payload: {
  backup: Record<string, unknown>
  passphrase?: string | null
  mode: BackupImportMode
  categories: BackupCategory[]
  include_secrets: boolean
  install_missing_plugins: boolean
}) => postJson<BackupImportReport>('/api/v1/system/config-backup/import', payload)
