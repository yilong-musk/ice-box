// SPDX-License-Identifier: GPL-3.0-or-later

/** Platform-neutral DTOs and application API. No transport imports. */
import type { ErrorCode } from "./errorCodes";
import type { LanguagePreference, ResolvedLanguage } from "../lib/language";


export type CoreStatus =
  | "stopped"
  | "starting"
  | "running"
  | "stopping"
  | "error";


/** Backend i18n payload: frontend runs `t(key, params)` (FE-5). */
export type UiMessage = {
  key: string;
  params?: Record<string, string>;
};


export type CoreState = {
  status: CoreStatus;
  message: UiMessage | null;
  inbound_host: string | null;
  inbound_port: number | null;
};


/** Active traffic-capture backend (`docs/tun.md`; derived only from the runtime controller). */
export type TrafficCapture = "inactive" | "system_proxy" | "tun";


/** TUN capture lifecycle (`docs/tun.md`). */
export type TunStatus =
  | "disabled"
  | "preparing"
  | "enabled"
  | "stopping"
  | "permission_required"
  | "error"
  | "recovery_required";


/** Per-process memory for the Home memory row. `null` parts are unreadable
* (e.g. a privileged macOS core); `bands` are backend-owned, so the UI never
* guesses a platform metric. Scope: `docs/architecture.md` ("Runtime reads and
* diagnostics"). */
export type MemoryUsage = {
  app_bytes: number | null;
  core_bytes: number | null;
  total_bytes: number;
  bands: MemoryBands;
};

/** Where the memory readout turns yellow (`warn_mb`) and red (`bad_mb`), in
 * whole MB. */
export type MemoryBands = {
  warn_mb: number;
  bad_mb: number;
};


/** Home's current exit. Member lists stay on the Nodes page. */
export type SelectedOutbound = {
  tag: string;
  outbound_type: string;
  group_now: string | null;
  landing_ip?: string | null;
  landing_country?: string | null;
  /** Set while the core is running and exit probing is enabled. */
  landing_probe?: "ok" | "down" | "probing" | null;
  origin_ip?: string | null;
  origin_country?: string | null;
};


export type StatusResponse = {
  revision?: number;
  sampled_at_ms?: number;
  refresh_pending?: boolean;
  workers?: Array<{ name: string; alive: boolean; restarts: number }>;
  diagnostics?: {
    checked_at_ms: number | null;
    age_ms: number | null;
    stale: boolean;
    error: UiMessage | null;
  };
  core: CoreState;
  subscription_count: number;
  memory: MemoryUsage;
  proxy_recovery_warning: UiMessage[] | null;
  system_proxy_applied: boolean | null;
  system_proxy_recorded: boolean | null;
  system_proxy_available: boolean;
  // --- TUN capture status ---
  /** Derived from the runtime controller, never from `configured_tun`. */
  traffic_capture: TrafficCapture;
  /** Committed desire only; not proof TUN is active. */
  configured_tun: boolean;
  tun_status: TunStatus;
  tun_interface: string | null;
  tun_error: AppErrorPayload | null;
  capture_transition_id: string | null;
  /** False disables the switch while the platform gate is pending or failed. */
  tun_available: boolean;
  tun_unavailable_reason: UiMessage | null;
  /** Hide the TUN card and switches entirely (gate blocked upstream). */
  tun_ui_hidden: boolean;
  /** Windows (#4178): the IPv6 switches only affect the system proxy. */
  tun_ipv6_disabled: boolean;
  /** Read-only probe that drives the helper install/remove actions. */
  helper_installed: boolean;
  /** macOS only in this release; hides the helper actions and its guide. */
  helper_supported: boolean;
  /** False hides the Startup card, so the switch never offers a failing action. */
  launch_at_login_supported: boolean;
  /** False on Linux `.deb`, which opens the release page instead. */
  in_app_update_supported?: boolean;
  /** The helper's core drifted from the bundled one; TUN stays blocked. */
  helper_stale: boolean;
  /** Windows task elevation ready. False: run `ensureTunElevation` (one UAC)
  * before saving the TUN-on desire. Always true elsewhere. */
  tun_elevation_ready: boolean;
  /** macOS only; never infer this from the user agent. */
  tray_display_supported: boolean;
  /** Mobile VPN consent. Omitted on desktop. */
  vpn_permission?: "unknown" | "granted" | "denied";
  /** Mobile tunnel lifecycle. Omitted on desktop. */
  tunnel_status?: "stopped" | "connecting" | "connected" | "disconnecting" | "error";
  /** Android only. True when the app is exempt from battery optimization. */
  battery_unrestricted?: boolean;
  /** Android only. True when Private DNS is pinned to a hostname. */
  private_dns_strict?: boolean;
  /** Android only. True when this app is the system always-on VPN. */
  always_on_vpn?: boolean;
  has_nodes?: boolean;
  selected_outbound?: SelectedOutbound | null;
};


export type ProxyMode = "rule" | "global" | "direct";

/** Android per-app routing override. `follow` keeps the active rules/mode. */
export type AppProxyMode = "follow" | "proxy" | "direct" | "block";

/** An installed Android application the Apps page can route. */
export type InstalledApp = {
  package_name: string;
  label: string;
  /** Preinstalled / system image application. */
  system: boolean;
  /** Optional `data:image/...;base64,...` launcher icon. */
  icon: string | null;
};


/** Stored on every platform; the Settings control is macOS only. */
export type TrayDisplayMode = "icon_and_speed" | "icon" | "speed";


/** Validated TUN capture parameters (`docs/tun.md`). Only `enabled` is user-facing. */
export type TunSettings = {
  enabled: boolean;
  interface_name: string | null;
  ipv4_address: string;
  ipv6_address: string;
  mtu: number;
  auto_route: boolean;
  strict_route: boolean;
  stack: string;
  dns_hijack: boolean;
};


export type AppSettings = {
  mixed_listen: string;
  mixed_port: number;
  clash_api_listen: string;
  clash_api_port: number;
  selected_tag: string | null;
  auto_set_system_proxy: boolean;
  /** Restored by launch when true. */
  proxy_service_enabled: boolean;
  allow_lan: boolean;
  /** Off pins DNS to IPv4-only. Windows TUN stays IPv4-only either way. */
  ipv6: boolean;
  /** Requires `ipv6`. */
  prefer_ipv6: boolean;
  proxy_mode: ProxyMode;
  /** Keyed by application id. */
  app_proxies?: Record<string, AppProxyMode>;
  tun: TunSettings;
  /** "system" follows the OS locale. */
  language: LanguagePreference;
  /** Defaults to on. */
  check_app_updates: boolean;
  /** Defaults to on; off skips third-party Cloudflare trace requests. */
  probe_exit_ip: boolean;
  /** macOS menu-bar item: icon + live speed, icon only, or speed only. */
  tray_display_mode: TrayDisplayMode;
  /** Starts into the tray and restores the last capture state. */
  launch_at_login: boolean;
};


export type SubscriptionAutoUpdateInterval =
  | "one_hour"
  | "three_hours"
  | "six_hours"
  | "twelve_hours"
  | "twenty_four_hours";


export type SubscriptionMeta = {
  id: string;
  name: string;
  url: string;
  active: boolean;
  format: string;
  node_count: number;
  group_count: number;
  rule_count: number;
  has_dns: boolean;
  parse_warnings: UiMessage[];
  last_updated: string | null;
  last_error: UiMessage | null;
  etag: string | null;
  last_modified: string | null;
  /** From the last successful fetch, when reported. */
  userinfo: SubscriptionUserInfo | null;
  /** Verbatim entries the provider embeds in the proxy list. */
  provider_info: string[];
  /** Absent from an older backend, which leaves the header counters only. */
  provider_lines?: ClassifiedProviderLine[];
  auto_update: boolean;
  auto_update_interval: SubscriptionAutoUpdateInterval | null;
  /** File imports cannot refresh. */
  source?: "remote" | "file";
};


/** Role the core assigns to one provider-info line. */
export type ProviderInfoRole = "expiry" | "remaining" | "used" | "quota" | "meta";

/** One embedded info line plus the role the card formats. `text` is verbatim. */
export type ClassifiedProviderLine = {
  text: string;
  role: ProviderInfoRole;
  long_term: boolean;
};

export type SubscriptionUserInfo = {
  upload: number;
  download: number;
  /** Bytes; `0` when the provider reports no quota. */
  total: number;
  /** Unix seconds; absent without an expiry. */
  expire?: number | null;
};


export type NodeInfo = {
  tag: string;
  outbound_type: string;
  /** Live member currently used by a strategy group (Clash API `now`); null when core not running. */
  group_now: string | null;
  /** Live member tags of a strategy group; null for leaf nodes or when core not running. */
  group_all: string[] | null;
  /** Whether the tag is favorited in the active subscription. Optional for older fixtures. */
  favorite?: boolean;
  /** Position in the favorites list (0 = newest). Optional/absent when not favorited. */
  favorite_rank?: number | null;
};


export type DelayTestResponse = {
  tag: string;
  delay_ms: number;
};

export type GroupSelectionResponse = {
  /** The node after the pick. */
  selected_tag: string | null;
};


export type TrafficSample = {
  up: number;
  down: number;
};


export type TrafficPoint = TrafficSample & { t: number };


export type TrafficSnapshot = {
  points: TrafficPoint[];
  latest: TrafficSample | null;
  /** Highest rate during the current proxy run. */
  peak: TrafficSample | null;
};


export type TrafficDelta = {
  generation: number;
  cursor: number | null;
  points: TrafficPoint[];
  latest: TrafficSample | null;
  peak: TrafficSample | null;
};


export type SettingsPatch = {
  mixed_listen?: string;
  mixed_port?: number;
  selected_tag?: string | null;
  auto_set_system_proxy?: boolean;
  /** Home start/stop owns this. */
  proxy_service_enabled?: boolean;
  allow_lan?: boolean;
  ipv6?: boolean;
  prefer_ipv6?: boolean;
  proxy_mode?: ProxyMode;
  /** Replaces the whole map; `{}` clears it. */
  app_proxies?: Record<string, AppProxyMode>;
  tun?: Partial<TunSettings> & { interface_name?: string | null };
  language?: LanguagePreference;
  check_app_updates?: boolean;
  probe_exit_ip?: boolean;
  tray_display_mode?: TrayDisplayMode;
  /** Set by the login-item path, not the form autosave. */
  launch_at_login?: boolean;
};


export type AppErrorPayload = {
  code: ErrorCode | string;
  message: string;
};


export type CheckAppUpdateResponse = {
  available: boolean;
  version: string | null;
  notes: string | null;
  skipped: boolean;
  should_prompt: boolean;
};


export type UpdateProgressPayload = {
  phase: string;
  downloaded: number;
  content_length: number | null;
};


export type RuleTypeCount = {
  rule_type: string;
  count: number;
};


export type RuleOverview = {
  total: number;
  /** Disabled fingerprints still matching a current rule. */
  disabled: number;
  custom: number;
  rule_sets: number;
  /** Most frequent first. */
  types: RuleTypeCount[];
};


/** Where one rule-set the active profile needs comes from. */
export type RuleSetStatus = {
  tag: string;
  /** Remote set, `geoip` / `geosite` code, bundled marker, or local file. */
  source: "download" | "geo" | "bundled" | "local";
  /** Without query or credentials. */
  url?: string;
  /** `pending`: nothing usable yet, so the rules that need it are skipped. */
  state: "downloaded" | "bundled" | "pending" | "local";
  /** Unix seconds of the last download that brought new content. */
  updated_at?: number;
  /** Unix seconds of the last successful check. */
  checked_at?: number;
  items?: number;
  last_error?: string;
};

export type RuleRow = {
  /** Null for custom rules. */
  index: number | null;
  fingerprint: string;
  rule: Record<string, unknown>;
  custom: boolean;
  disabled: boolean;
  rule_type: string;
};


export type ListRulesRequest = {
  keyword?: string | null;
  type?: string | null;
  /** "all" | "disabled" | "enabled" */
  disabled?: "all" | "disabled" | "enabled" | null;
  /** true = custom rules only, false = subscription rules only. */
  custom?: boolean | null;
  offset: number;
  limit: number;
};


export type ListRulesResponse = {
  total: number;
  offset: number;
  limit: number;
  items: RuleRow[];
};

/** Desktop-only MCP service exposed to Agent clients. */
export type McpStatus = {
  supported: boolean;
  enabled: boolean;
  running: boolean;
  endpoint: string | null;
  client_count: number;
  tool_count: number;
  bridge_executable: string;
  bridge_args: string[];
  /** Ready-to-paste MCP client configuration; never contains the control token. */
  client_config: string;
  error: string | null;
};

/** Shared by the desktop shell and the mobile shell. */
export interface CoreApi {
  getStatus(): Promise<StatusResponse>;
  listSubscriptions(): Promise<SubscriptionMeta[]>;
  listNodes(): Promise<NodeInfo[]>;
  setSelectedNode(tag: string): Promise<void>;
  /** A local preference that never reloads the core. */
  setNodeFavorite(tag: string, favorite: boolean): Promise<void>;
  /** Resolves with the node after the pick. */
  setGroupSelection(group: string, member: string): Promise<GroupSelectionResponse>;
  testNodeDelay(tag: string): Promise<DelayTestResponse>;
  getTrafficSnapshot(): Promise<TrafficSnapshot>;
  getTrafficSince(cursor?: number | null): Promise<TrafficDelta>;
  listenCoreStatusChanged(handler: () => void): Promise<() => void>;
  listenStateChanged(handler: () => void): Promise<() => void>;
  listenTrafficSample(handler: (payload: TrafficPoint) => void): Promise<() => void>;
  start(): Promise<void>;
  stop(): Promise<void>;
  /** Empty while the core is stopped. The Connections page owns this list. */
  listConnections(): Promise<ConnectionsResponse>;
  /** Home list: session totals plus the busiest 100 rows, not the full table. */
  getConnectionStats(): Promise<ConnectionStats>;
  closeConnection(id: string): Promise<void>;
  closeAllConnections(): Promise<void>;
  getRuntimeConfig(): Promise<string>;
  getSettings(): Promise<AppSettings>;
  saveSettings(patch: SettingsPatch): Promise<void>;
  setProxyMode(mode: ProxyMode): Promise<void>;
  /** Android only: installed applications, user apps first. */
  listApps(): Promise<InstalledApp[]>;
  /** Android only: persist one app's routing override and reload the tunnel. */
  setAppProxy(packageName: string, mode: AppProxyMode): Promise<void>;
  addSubscription(url: string, name?: string, autoUpdate?: boolean, interval?: SubscriptionAutoUpdateInterval): Promise<SubscriptionMeta>;
  /** Import a sing-box JSON document. The body is not a subscription URL. */
  importSubscriptionFile(content: string, name?: string): Promise<SubscriptionMeta>;
  removeSubscription(id: string): Promise<{ ok: boolean; apply_warning?: AppErrorPayload }>;
  updateSubscription(id: string): Promise<SubscriptionMeta>;
  setSubscriptionActive(id: string, active: boolean): Promise<SubscriptionMeta>;
  setSubscriptionAutoUpdate(id: string, autoUpdate: boolean, interval: SubscriptionAutoUpdateInterval): Promise<SubscriptionMeta>;
  /** The list keeps URLs redacted. */
  subscriptionShare(id: string, kind: "url" | "singbox"): Promise<string>;
  /** The text never returns to the page. */
  copySubscriptionShare(id: string, kind: "url" | "singbox"): Promise<void>;
  /** `"cancelled"` when the save dialog is dismissed. */
  exportSubscriptionSingbox(id: string, name: string, title: string): Promise<"saved" | "cancelled">;
  getRuleOverview(): Promise<RuleOverview>;
  getRuleSetStatus(): Promise<RuleSetStatus[]>;
  /** Resolves with the new status. */
  refreshRuleSets(): Promise<RuleSetStatus[]>;
  listRules(req: ListRulesRequest): Promise<ListRulesResponse>;
  setRuleDisabled(fingerprint: string, disabled: boolean): Promise<{ ok: boolean; disabled: boolean; apply_warning?: AppErrorPayload }>;
  addCustomRule(rule: Record<string, unknown>): Promise<{ ok: boolean; fingerprint: string; apply_warning?: AppErrorPayload }>;
  updateCustomRule(fingerprint: string, rule: Record<string, unknown>): Promise<{ ok: boolean; fingerprint: string; apply_warning?: AppErrorPayload }>;
  removeCustomRule(fingerprint: string): Promise<{ ok: boolean; apply_warning?: AppErrorPayload }>;
}

/** One live connection tracked by the core. */
export interface ConnectionRow {
  id: string;
  /** `tcp` or `udp`. */
  network: string;
  /** `type/tag`, for example `mixed/mixed-in`. */
  inbound: string;
  /** `ip:port`; empty when unknown. */
  source: string;
  /** Destination domain; empty for a bare-IP destination. */
  host: string;
  /** Destination IP; empty when the destination is a domain. */
  destination_ip: string;
  destination_port: string;
  /** Empty when the core could not resolve it. */
  process_path: string;
  /** Bytes so far. */
  upload: number;
  download: number;
  /** Unix milliseconds; null when the timestamp did not parse. */
  start_ms: number | null;
  /** Exit node first, route target last. */
  chains: string[];
  /** Matched rule with its action, or `final`. */
  rule: string;
}

/** Session totals plus the busiest connections for the Home card.
 * `connections` is capped at 100; `count` is the full live total. */
export interface ConnectionStats {
  /** False while stopped; the figures are then zero. */
  running: boolean;
  count: number;
  upload_total: number;
  download_total: number;
  /** Busiest connections, most traffic first. Not the full table. */
  connections: ConnectionRow[];
}

export interface ConnectionsResponse {
  /** False while stopped; the list is then empty. */
  running: boolean;
  /** Since the core started. */
  upload_total: number;
  download_total: number;
  connections: ConnectionRow[];
}

/** Desktop capture: system proxy, TUN recovery, and the privileged helper. */
export interface DesktopCaptureApi {
  stopSystemProxy(): Promise<void>;
  recoverTun(): Promise<UiMessage[]>;
  installHelper(): Promise<void>;
  uninstallHelper(): Promise<void>;
  ensureTunElevation(): Promise<void>;
  removeTunElevation(): Promise<void>;
}

/** Desktop shell: window, tray, updater, data directory, and the proxy terminal. */
export interface DesktopShellApi {
  listenWindowHidden(handler: () => void): Promise<() => void>;
  listenWindowShown(handler: () => void): Promise<() => void>;
  listenTrayUpdateClick(handler: () => void): Promise<() => void>;
  revealDataDir(): Promise<void>;
  /** Settings footer: open the project's GitHub page in the system browser. */
  openProjectPage(): Promise<void>;
  copyProxyCommand(): Promise<void>;
  openProxyTerminal(): Promise<void>;
  restoreLaunchProxy(): Promise<void>;
  checkAppUpdate(background?: boolean, startup?: boolean): Promise<CheckAppUpdateResponse>;
  recordUpdatePrompt(): Promise<void>;
  recordAppUpdateCheck(): Promise<void>;
  skipAppUpdate(version: string): Promise<void>;
  installAppUpdate(): Promise<void>;
  /** Linux `.deb` and Android. */
  openAppDownload(): Promise<void>;
  /** Android: system prompt to ignore battery optimization. No-op on desktop. */
  requestBatteryExemption(): Promise<void>;
  /** Android: open the system network screen. No-op on desktop. */
  openNetworkSettings(): Promise<void>;
  /** Android: open the system VPN screen. No-op on desktop. */
  openVpnSettings(): Promise<void>;
  /** Android only; desktop opens the data folder instead. */
  exportCoreLog(): Promise<"saved" | "cancelled">;
  listenAppUpdateProgress(handler: (payload: UpdateProgressPayload) => void): Promise<() => void>;
  setTrayLanguage(language: ResolvedLanguage): Promise<void>;
  setTrayUpdateAvailable(version: string | null): Promise<void>;
  /** Only then do desktop status polls refresh live group `now`. */
  setHomeActive(active: boolean): Promise<void>;
  /** Drops the lowercase keyword index. */
  releaseRuleSearch(): Promise<void>;
}

/** Desktop-only local MCP bridge. Mobile and browser clients report unsupported. */
export interface McpApi {
  getMcpStatus(): Promise<McpStatus>;
  setMcpEnabled(enabled: boolean): Promise<McpStatus>;
  restartMcp(): Promise<McpStatus>;
}

/** The mobile transport no-ops the desktop-only methods. */
export interface ApiContract extends CoreApi, DesktopCaptureApi, DesktopShellApi, McpApi {}
