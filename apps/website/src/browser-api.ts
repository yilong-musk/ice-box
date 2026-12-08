// SPDX-License-Identifier: GPL-3.0-or-later

import type {
  ApiContract,
  AppSettings,
  AppProxyMode,
  CheckAppUpdateResponse,
  ConnectionRow,
  ConnectionStats,
  ConnectionsResponse,
  DelayTestResponse,
  GroupSelectionResponse,
  InstalledApp,
  ListRulesRequest,
  ListRulesResponse,
  McpStatus,
  NodeInfo,
  ProxyMode,
  RuleOverview,
  RuleSetStatus,
  StatusResponse,
  SubscriptionAutoUpdateInterval,
  SubscriptionMeta,
  TrafficDelta,
  TrafficSnapshot,
  SettingsPatch,
  UiMessage,
} from "../../../apps/desktop/src/api/contracts";
import { formatQuota } from "../../../apps/desktop/src/lib/traffic";
import { copyText } from "../../../apps/desktop/src/lib/clipboard";
import { APP_VERSION } from "../../../apps/desktop/src/lib/appVersion";
import {
  readLanguagePreference,
  resolveLanguage,
  type ResolvedLanguage,
} from "../../../apps/desktop/src/lib/language";
import { DEMO_SCENES, demoDirectRule, demoLandingCountry } from "./demo-locale";
import { marketingText } from "./i18n";
import type { UpdateProgressPayload } from "../../../apps/desktop/src/api/contracts";
import {
  coreLogExportFilename,
  saveTextFile,
  singboxExportFilename,
} from "../../../apps/desktop/src/lib/saveFile";

export type {
  AppErrorPayload,
  AppSettings,
  CoreState,
  DelayTestResponse,
  ListRulesRequest,
  ListRulesResponse,
  NodeInfo,
  ProxyMode,
  RuleOverview,
  RuleRow,
  RuleSetStatus,
  StatusResponse,
  SubscriptionAutoUpdateInterval,
  SubscriptionMeta,
  TrafficDelta,
  TrafficPoint,
  TrafficSample,
  TrafficSnapshot,
  SettingsPatch,
  UiMessage,
} from "../../../apps/desktop/src/api/contracts";

/** README / CI screenshot mode (`demo.html?capture=1`) freezes traffic and skips mock latency. */
function isCaptureMode(): boolean {
  return typeof window !== "undefined" && new URLSearchParams(window.location.search).get("capture") === "1";
}

const CAPTURE_NOW = Date.UTC(2026, 0, 15, 12, 0, 0);
const DEMO_LANDING_IP = "203.0.113.42";
const DEMO_ORIGIN_IP = "198.51.100.7";

/** UI language the Live Demo is showing right now. */
function demoLanguage(): ResolvedLanguage {
  return resolveLanguage(readLanguagePreference());
}
const TOKYO_NODE = "🇯🇵 Tokyo / edge-01";
const SINGAPORE_NODE = "🇸🇬 Singapore / edge-02";
const LOS_ANGELES_NODE = "🇺🇸 Los Angeles / edge-03";

const settings: AppSettings = {
  mixed_listen: "127.0.0.1",
  mixed_port: 17890,
  clash_api_listen: "127.0.0.1",
  clash_api_port: 19090,
  selected_tag: LOS_ANGELES_NODE,
  auto_set_system_proxy: true,
  proxy_service_enabled: false,
  tray_display_mode: "icon_and_speed",
  launch_at_login: false,
  allow_lan: false,
  ipv6: true,
  prefer_ipv6: false,
  proxy_mode: "rule",
  app_proxies: {},
  language: "en",
  check_app_updates: true,
  probe_exit_ip: true,
  tun: {
    enabled: false,
    interface_name: null,
    ipv4_address: "172.19.0.1/30",
    ipv6_address: "fdfe:dcba:9876::1/126",
    mtu: 9000,
    auto_route: true,
    strict_route: true,
    stack: "gvisor",
    dns_hijack: true,
  },
};

const personalNodes: NodeInfo[] = [
  { tag: TOKYO_NODE, outbound_type: "vmess", group_now: null, group_all: null },
  { tag: SINGAPORE_NODE, outbound_type: "trojan", group_now: null, group_all: null },
  { tag: LOS_ANGELES_NODE, outbound_type: "shadowsocks", group_now: null, group_all: null },
  { tag: "🇩🇪 Frankfurt / edge-04", outbound_type: "hysteria2", group_now: null, group_all: null },
  { tag: "🇰🇷 Seoul / edge-05", outbound_type: "vless", group_now: null, group_all: null },
  { tag: "🇭🇰 Hong Kong / edge-06", outbound_type: "trojan", group_now: null, group_all: null },
  { tag: "🇦🇺 Sydney / edge-07", outbound_type: "shadowsocks", group_now: null, group_all: null },
  { tag: "🇬🇧 London / edge-08", outbound_type: "vless", group_now: null, group_all: null },
  { tag: "🇺🇸 New York / edge-09", outbound_type: "vmess", group_now: null, group_all: null },
  { tag: "🇨🇦 Toronto / edge-10", outbound_type: "trojan", group_now: null, group_all: null },
  { tag: "🇳🇱 Amsterdam / edge-11", outbound_type: "hysteria2", group_now: null, group_all: null },
  { tag: "🇫🇷 Paris / edge-12", outbound_type: "shadowsocks", group_now: null, group_all: null },
  { tag: "🇮🇳 Mumbai / edge-13", outbound_type: "vless", group_now: null, group_all: null },
  { tag: "🇦🇪 Dubai / edge-14", outbound_type: "trojan", group_now: null, group_all: null },
  { tag: "🇧🇷 São Paulo / edge-15", outbound_type: "vmess", group_now: null, group_all: null },
  { tag: "🇨🇭 Zurich / edge-16", outbound_type: "hysteria2", group_now: null, group_all: null },
  { tag: "🇯🇵 Osaka / edge-17", outbound_type: "vless", group_now: null, group_all: null },
  { tag: "🇫🇮 Helsinki / edge-18", outbound_type: "trojan", group_now: null, group_all: null },
  { tag: "🇿🇦 Johannesburg / edge-35", outbound_type: "vless", group_now: null, group_all: null },
  { tag: "🇦🇷 Buenos Aires / edge-36", outbound_type: "hysteria2", group_now: null, group_all: null },
];

/**
 * Each demo subscription exposes a different node list, so switching profiles
 * changes the Nodes and Home pages. Every list keeps the two tags referenced
 * by the rules and log fixtures.
 */
const workNodes = personalNodes.slice(0, 12);

const streamingNodes: NodeInfo[] = [
  ...personalNodes,
  { tag: "🇯🇵 Fukuoka / edge-19", outbound_type: "trojan", group_now: null, group_all: null },
  { tag: "🇸🇬 Jurong / edge-20", outbound_type: "vless", group_now: null, group_all: null },
  { tag: "🇺🇸 Seattle / edge-21", outbound_type: "hysteria2", group_now: null, group_all: null },
  { tag: "🇺🇸 Miami / edge-22", outbound_type: "vmess", group_now: null, group_all: null },
  { tag: "🇨🇦 Vancouver / edge-23", outbound_type: "shadowsocks", group_now: null, group_all: null },
  { tag: "🇬🇧 Manchester / edge-24", outbound_type: "trojan", group_now: null, group_all: null },
  { tag: "🇩🇪 Berlin / edge-25", outbound_type: "vless", group_now: null, group_all: null },
  { tag: "🇫🇷 Marseille / edge-26", outbound_type: "hysteria2", group_now: null, group_all: null },
  { tag: "🇳🇱 Rotterdam / edge-27", outbound_type: "vmess", group_now: null, group_all: null },
  { tag: "🇨🇭 Geneva / edge-28", outbound_type: "shadowsocks", group_now: null, group_all: null },
  { tag: "🇸🇪 Stockholm / edge-29", outbound_type: "trojan", group_now: null, group_all: null },
  { tag: "🇳🇴 Oslo / edge-30", outbound_type: "vless", group_now: null, group_all: null },
  { tag: "🇮🇹 Milan / edge-31", outbound_type: "hysteria2", group_now: null, group_all: null },
  { tag: "🇪🇸 Madrid / edge-32", outbound_type: "vmess", group_now: null, group_all: null },
  { tag: "🇵🇱 Warsaw / edge-33", outbound_type: "shadowsocks", group_now: null, group_all: null },
  { tag: "🇹🇷 Istanbul / edge-34", outbound_type: "trojan", group_now: null, group_all: null },
];

/** Fields shared by every demo connection, before host and rule are filled. */
type DemoConnectionFields = {
  port: string;
  network: "tcp" | "udp";
  chains: string[];
  process: string;
  /** Seconds the connection had been open when the demo started. */
  ageSec: number;
  /** Bytes already transferred when the demo started. */
  upBytes: number;
  downBytes: number;
  /** Bytes per second from then on. */
  up: number;
  down: number;
};

/** A demo connection: where it goes and how fast it moves, in bytes per second. */
type DemoConnection = DemoConnectionFields & {
  host: string;
  rule: string;
};

/** A fixed connection, or the one direct connection whose host and rule follow the UI language. */
type DemoConnectionTemplate =
  | (DemoConnectionFields & { host: string; rule: string })
  | (DemoConnectionFields & { local: true });

const MB = 1024 * 1024;

/**
 * Downloads span about one order of magnitude, so every row's usage bar is
 * visible next to the largest one. Each rate is small next to its starting
 * total, so the ratios hold for the minutes someone looks at the demo.
 */
const DEMO_CONNECTIONS: DemoConnectionTemplate[] = [
  { host: "api.github.com", port: "443", network: "tcp", chains: [LOS_ANGELES_NODE, "proxy"], rule: "domain_suffix=github.com => route(proxy)", process: "/usr/bin/git", ageSec: 12, upBytes: 0.6 * MB, downBytes: 18 * MB, up: 2_400, down: 60_000 },
  { host: "rr4---sn-ogul7n7s.googlevideo.com", port: "443", network: "udp", chains: [LOS_ANGELES_NODE, "proxy"], rule: "rule_set=geosite-youtube => route(proxy)", process: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", ageSec: 187, upBytes: 1.2 * MB, downBytes: 48 * MB, up: 3_000, down: 160_000 },
  { host: "chatgpt.com", port: "443", network: "tcp", chains: [LOS_ANGELES_NODE, "proxy"], rule: "rule_set=geosite-openai => route(proxy)", process: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", ageSec: 431, upBytes: 0.9 * MB, downBytes: 11 * MB, up: 900, down: 12_000 },
  { host: "registry.npmjs.org", port: "443", network: "tcp", chains: [LOS_ANGELES_NODE, "proxy"], rule: "final", process: "/usr/local/bin/node", ageSec: 3, upBytes: 0.2 * MB, downBytes: 7 * MB, up: 1_100, down: 90_000 },
  { local: true, port: "443", network: "tcp", chains: ["direct"], process: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", ageSec: 64, upBytes: 0.4 * MB, downBytes: 26 * MB, up: 600, down: 85_000 },
  { host: "mtalk.google.com", port: "5228", network: "tcp", chains: [LOS_ANGELES_NODE, "proxy"], rule: "domain_suffix=google.com => route(proxy)", process: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", ageSec: 3_720, upBytes: 0.1 * MB, downBytes: 2.5 * MB, up: 0, down: 0 },
  { host: "", port: "123", network: "udp", chains: ["direct"], rule: "ip_is_private => route(direct)", process: "", ageSec: 28, upBytes: 0.05 * MB, downBytes: 1.8 * MB, up: 0, down: 0 },
  { host: "slack.com", port: "443", network: "tcp", chains: [LOS_ANGELES_NODE, "proxy"], rule: "domain_suffix=slack.com => route(proxy)", process: "/Applications/Slack.app/Contents/MacOS/Slack", ageSec: 912, upBytes: 0.3 * MB, downBytes: 4 * MB, up: 300, down: 2_000 },
];

function demoConnectionTemplates(): DemoConnection[] {
  const language = demoLanguage();
  const scene = DEMO_SCENES[language];
  return DEMO_CONNECTIONS.map((row) =>
    "local" in row
      ? {
          port: row.port,
          network: row.network,
          chains: row.chains,
          process: row.process,
          ageSec: row.ageSec,
          upBytes: row.upBytes,
          downBytes: row.downBytes,
          up: row.up,
          down: row.down,
          host: scene.localHost,
          rule: demoDirectRule(language),
        }
      : row,
  );
}

/** Milliseconds before a closed demo connection is dialled again. */
const DEMO_RECONNECT_MS = 4000;

type LiveDemoConnection = {
  id: string;
  startMs: number;
  /** When the counters started growing at the template rates. */
  countFromMs: number;
  /** A reconnected connection starts from zero bytes. */
  fresh: boolean;
  reopenAtMs: number;
};

let demoConnectionSequence = 0;
let demoConnectionState: LiveDemoConnection[] | null = null;

function liveDemoConnections(): LiveDemoConnection[] {
  demoConnectionState ??= DEMO_CONNECTIONS.map((template) => ({
    id: `demo-connection-${++demoConnectionSequence}`,
    startMs: demoNowMs() - template.ageSec * 1000,
    countFromMs: demoNowMs(),
    fresh: false,
    reopenAtMs: 0,
  }));
  return demoConnectionState;
}

/** Live connections with counters that keep growing. */
function demoConnections(): ConnectionsResponse {
  if (!running) {
    return { running: false, upload_total: 0, download_total: 0, connections: [] };
  }
  const now = demoNowMs();
  const connections: ConnectionRow[] = [];
  const templates = demoConnectionTemplates();
  liveDemoConnections().forEach((live, index) => {
    const template = templates[index];
    if (live.reopenAtMs > now) return;
    if (live.reopenAtMs !== 0) {
      // The app behind a closed connection dials again.
      live.id = `demo-connection-${++demoConnectionSequence}`;
      live.startMs = live.reopenAtMs;
      live.countFromMs = live.reopenAtMs;
      live.fresh = true;
      live.reopenAtMs = 0;
    }
    const seconds = Math.max(0, (now - live.countFromMs) / 1000);
    connections.push({
      id: live.id,
      network: template.network,
      inbound: "mixed/mixed-in",
      source: `127.0.0.1:${51000 + index}`,
      host: template.host,
      destination_ip: template.host ? "" : "192.168.1.1",
      destination_port: template.port,
      process_path: template.process,
      upload: Math.round((live.fresh ? 4_096 : template.upBytes) + template.up * seconds),
      download: Math.round((live.fresh ? 16_384 : template.downBytes) + template.down * seconds),
      start_ms: live.startMs,
      chains: template.chains,
      rule: template.rule,
    });
  });
  return {
    running: true,
    upload_total: 48 * MB + connections.reduce((sum, row) => sum + row.upload, 0),
    download_total: 1_900 * MB + connections.reduce((sum, row) => sum + row.download, 0),
    connections,
  };
}

/** Matches `HOME_CONNECTION_LIMIT` in ice-runtime. The Home card scrolls these. */
const HOME_CONNECTION_LIMIT = 100;

function demoConnectionStats(): ConnectionStats {
  const live = demoConnections();
  const connections = [...live.connections]
    .sort(
      (a, b) =>
        b.upload + b.download - (a.upload + a.download) ||
        (b.start_ms ?? 0) - (a.start_ms ?? 0) ||
        (a.id < b.id ? -1 : a.id > b.id ? 1 : 0),
    )
    .slice(0, HOME_CONNECTION_LIMIT);
  return {
    running: live.running,
    count: live.connections.length,
    upload_total: live.upload_total,
    download_total: live.download_total,
    connections,
  };
}

function closeDemoConnections(match: (live: LiveDemoConnection) => boolean): void {
  const now = demoNowMs();
  for (const live of liveDemoConnections()) {
    if (live.reopenAtMs <= now && match(live)) live.reopenAtMs = now + DEMO_RECONNECT_MS;
  }
}

/** Capture mode freezes timestamps, so README screenshots stay reproducible. */
function demoNowMs(): number {
  return isCaptureMode() ? CAPTURE_NOW : Date.now();
}

/**
 * Capture mode freezes expiration dates too, but the UI compares them with the
 * real clock. A date derived from `CAPTURE_NOW` would therefore age into
 * "Expired"; pin capture-mode expiry far enough ahead instead.
 */
const CAPTURE_EXPIRY_MS = Date.UTC(2030, 0, 1);

function demoExpiryMs(days: number): number {
  const base = isCaptureMode() ? CAPTURE_EXPIRY_MS : Date.now();
  return base + days * 24 * 3600_000;
}

/** Demo quota: 125 GiB of a 500 GiB plan. */
const DEMO_QUOTA = {
  upload: 4 * 1024 ** 3,
  download: 121 * 1024 ** 3,
  total: 500 * 1024 ** 3,
  expire: Math.floor(demoExpiryMs(45) / 1000),
};

const subscriptions: SubscriptionMeta[] = [
  {
    id: "demo-profile",
    name: "Personal profile",
    url: "https://demo.ice-box.dev/profile.yaml",
    active: true,
    format: "Clash",
    node_count: personalNodes.length,
    group_count: 3,
    rule_count: 42,
    has_dns: true,
    parse_warnings: [],
    last_updated: new Date(demoNowMs() - 4 * 60_000).toISOString(),
    last_error: null,
    etag: null,
    last_modified: null,
    // Both shapes a provider can publish usage in: the `subscription-userinfo`
    // counters and the info entries embedded in the proxy list. A quarter
    // used (75% left): a green connection-style wash covers that share of the row.
    userinfo: { ...DEMO_QUOTA },
    provider_info: [
      `Traffic: ${formatQuota(DEMO_QUOTA.upload + DEMO_QUOTA.download)} | ${formatQuota(DEMO_QUOTA.total)}`,
      `Expire: ${new Date(DEMO_QUOTA.expire * 1000).toISOString().slice(0, 10)}`,
    ],
    provider_lines: [
      {
        text: `Traffic: ${formatQuota(DEMO_QUOTA.upload + DEMO_QUOTA.download)} | ${formatQuota(DEMO_QUOTA.total)}`,
        role: "quota",
        long_term: false,
      },
      {
        text: `Expire: ${new Date(DEMO_QUOTA.expire * 1000).toISOString().slice(0, 10)}`,
        role: "expiry",
        long_term: false,
      },
    ],
    auto_update: true,
    auto_update_interval: "one_hour",
  },
  {
    id: "demo-work",
    name: "Work profile",
    url: "https://demo.ice-box.dev/work-singbox.json",
    active: false,
    format: "sing-box",
    node_count: workNodes.length,
    group_count: 2,
    rule_count: 18,
    has_dns: false,
    parse_warnings: [],
    last_updated: new Date(demoNowMs() - 2 * 60 * 60_000).toISOString(),
    last_error: null,
    etag: "\"demo-work-3\"",
    last_modified: null,
    // Nearly used up (15% left): a yellow wash covers that share of the row.
    userinfo: {
      upload: 10 * 1024 ** 3,
      download: 160 * 1024 ** 3,
      total: 200 * 1024 ** 3,
      expire: Math.floor(demoExpiryMs(90) / 1000),
    },
    provider_info: [],
    auto_update: true,
    auto_update_interval: "six_hours",
    source: "remote",
  },
  {
    id: "demo-streaming",
    name: "Streaming profile",
    url: "https://demo.ice-box.dev/streaming.yaml",
    active: false,
    format: "Clash",
    node_count: streamingNodes.length,
    group_count: 4,
    rule_count: 0,
    has_dns: true,
    parse_warnings: [],
    last_updated: new Date(demoNowMs() - 26 * 60 * 60_000).toISOString(),
    last_error: null,
    etag: null,
    last_modified: new Date(demoNowMs() - 26 * 60 * 60_000).toUTCString(),
    // This provider reports usage in the list body instead of the header.
    // Almost exhausted (3% left): a red wash covers that share of the row.
    userinfo: null,
    provider_info: [
      "Traffic: 97 GB | 100 GB",
      `Expire: ${new Date(demoExpiryMs(120)).toISOString().slice(0, 10)}`,
    ],
    provider_lines: [
      { text: "Traffic: 97 GB | 100 GB", role: "quota", long_term: false },
      {
        text: `Expire: ${new Date(demoExpiryMs(120)).toISOString().slice(0, 10)}`,
        role: "expiry",
        long_term: false,
      },
    ],
    auto_update: false,
    auto_update_interval: null,
    source: "remote",
  },
];

/** Nodes loaded by each demo subscription; the active one drives the UI. */
const nodesBySubscription: Record<string, NodeInfo[]> = {
  "demo-profile": personalNodes,
  "demo-work": workNodes,
  "demo-streaming": streamingNodes,
};

/**
 * Ordered favorite tags per demo subscription (newest first). Kept separate
 * from the shared node fixtures so switching subscriptions shows its own set
 * and `listNodes` never mutates the fixtures.
 */
const favoritesBySubscription: Record<string, string[]> = {};

function activeFavorites(): string[] {
  const id = activeSubscription()?.id;
  return (id && favoritesBySubscription[id]) || [];
}

function activeSubscription(): SubscriptionMeta | undefined {
  return subscriptions.find((sub) => sub.active);
}

function activeNodes(): NodeInfo[] {
  return nodesBySubscription[activeSubscription()?.id ?? ""] ?? personalNodes;
}

const ruleRows = [
  { rule_type: "domain", rule: { domain: "github.com", outbound: LOS_ANGELES_NODE } },
  { rule_type: "domain_suffix", rule: { domain_suffix: "googleapis.com", outbound: SINGAPORE_NODE } },
  // The geoip code is filled from the current language when the row is read.
  { rule_type: "geoip", local: true, rule: { outbound: "direct" } },
  // route.final is not a rule, so the backend never lists it; end on a rule set.
  { rule_type: "rule_set", rule: { rule_set: "geosite-category-ads-all", outbound: "block" } },
].map((row, index) => ({
  index,
  fingerprint: `demo-rule-${index}`,
  rule: row.rule,
  custom: false,
  disabled: false,
  rule_type: row.rule_type,
  local: "local" in row,
}));

/** Rules as shown for the current language. The geoip row follows that country. */
function visibleRuleRows() {
  const geo = DEMO_SCENES[demoLanguage()].geo;
  return ruleRows.map(({ local, ...row }) =>
    local ? { ...row, rule: { geoip: geo, outbound: "direct" } } : row,
  );
}

let running = true;
let trafficTick = 0;
let mcpEnabled = true;
let mcpRunning = true;
/** Keeps imported ids unique after a demo subscription is deleted. */
let subscriptionSequence = subscriptions.length;

function demoMcpStatus(): McpStatus {
  const bridgeExecutable = "/Applications/ice-box.app/Contents/MacOS/ice-box";
  const bridgeArgs = [
    "--mcp-stdio",
    "--data-dir",
    "/Users/demo/Library/Application Support/com.yilong-musk.icebox",
  ];
  return {
    supported: true,
    enabled: mcpEnabled,
    running: mcpRunning,
    endpoint: mcpRunning ? "127.0.0.1:43001" : null,
    client_count: mcpRunning ? 1 : 0,
    tool_count: 34,
    bridge_executable: bridgeExecutable,
    bridge_args: bridgeArgs,
    client_config: JSON.stringify(
      { mcpServers: { "ice-box": { command: bridgeExecutable, args: bridgeArgs } } },
      null,
      2,
    ),
    error: null,
  };
}

const delay = (ms = 80) =>
  isCaptureMode() ? Promise.resolve() : new Promise<void>((resolve) => window.setTimeout(resolve, ms));

/**
 * The demo has no update feed. So visitors can see the update flow, a manual
 * "Check for Updates" always finds the next minor version; from then on the
 * background check reports the same version, so the sidebar arrow stays. The
 * background check never finds one on its own, and nothing ever prompts.
 * README captures never press the button, so they show no update.
 */
const demoUpdate = {
  offered: false,
  progressHandlers: new Set<(payload: UpdateProgressPayload) => void>(),
};

function demoNextVersion(): string {
  const [major = 0, minor = 0] = APP_VERSION.split(".").map((part) => Number.parseInt(part, 10) || 0);
  return `${major}.${minor + 1}.0`;
}

/** Shown under the update row once the simulated download finishes. */
function demoInstallMessage(): string {
  return marketingText("demo.updateNotInstalled", demoLanguage());
}

function demoSingboxConfig(): string {
  return "{\n  \"outbounds\": [\n    { \"type\": \"selector\", \"tag\": \"proxy\", \"outbounds\": [\"direct\"] }\n  ],\n  \"route\": { \"final\": \"proxy\" }\n}";
}

export const api = {
  async getStatus(): Promise<StatusResponse> {
    await delay();
    const tunLive = running && settings.tun.enabled;
    const systemProxyLive = running && !settings.tun.enabled;
    return {
      core: { status: running ? "running" : "stopped", message: null, inbound_host: "127.0.0.1", inbound_port: 17890 },
      subscription_count: subscriptions.length,
      proxy_recovery_warning: [],
      system_proxy_applied: systemProxyLive,
      system_proxy_recorded: systemProxyLive,
      system_proxy_available: true,
      // Green-band demo figure: the Live Demo and its screenshots must show a
      // real number, never `—`.
      memory: running
        ? {
            app_bytes: 38 * 1024 * 1024,
            core_bytes: 14 * 1024 * 1024,
            total_bytes: 52 * 1024 * 1024,
            bands: { warn_mb: 60, bad_mb: 100 },
          }
        : {
            app_bytes: 38 * 1024 * 1024,
            core_bytes: null,
            total_bytes: 38 * 1024 * 1024,
            bands: { warn_mb: 60, bad_mb: 100 },
          },
      traffic_capture: tunLive ? "tun" : systemProxyLive ? "system_proxy" : "inactive",
      configured_tun: settings.tun.enabled,
      tun_status: tunLive ? "enabled" : "disabled",
      tun_interface: tunLive ? "utun4" : null,
      tun_error: null,
      capture_transition_id: null,
      tun_available: true,
      tun_unavailable_reason: null,
      tun_ui_hidden: false,
      tun_ipv6_disabled: false,
      helper_installed: true,
      helper_supported: true,
      launch_at_login_supported: true,
      helper_stale: false,
      tun_elevation_ready: true,
      tray_display_supported: false,
      has_nodes: activeNodes().length > 0,
      selected_outbound: (() => {
        const nodes = activeNodes();
        const node = nodes.find((item) => item.tag === settings.selected_tag) ?? nodes[0];
        if (!node) return null;
        return {
          tag: node.tag,
          outbound_type: node.outbound_type,
          group_now: node.group_now,
          landing_ip: running ? DEMO_LANDING_IP : null,
          landing_probe: running ? "ok" : null,
          landing_country: running
            ? demoLandingCountry(node.group_now ?? node.tag, demoLanguage())
            : null,
          // A fixed "measured" origin, so the demo's map never shows the
          // "guessed" tag that only applies when the real direct probe fails.
          // The country follows the UI language.
          origin_ip: running ? DEMO_ORIGIN_IP : null,
          origin_country: running ? DEMO_SCENES[demoLanguage()].origin : null,
        };
      })(),
    };
  },
  async setHomeActive(): Promise<void> {},
  async releaseRuleSearch(): Promise<void> {},
  async getSettings(): Promise<AppSettings> { await delay(); return structuredClone(settings); },
  async restoreLaunchProxy(): Promise<void> {
    await delay();
    if (settings.proxy_service_enabled) {
      running = true;
    }
  },
  async start(): Promise<void> {
    await delay(180);
    running = true;
  },
  async saveSettings(patch: SettingsPatch): Promise<void> {
    await delay();
    const { tun, ...rest } = structuredClone(patch);
    Object.assign(settings, rest);
    if (tun) {
      settings.tun = { ...settings.tun, ...tun };
    }
    if (settings.prefer_ipv6) settings.ipv6 = true;
    if (!settings.ipv6) settings.prefer_ipv6 = false;
  },
  async checkAppUpdate(background = false): Promise<CheckAppUpdateResponse> {
    // A visitor's "Check for Updates" always finds one (see demoUpdate).
    await delay(background ? 80 : 700);
    if (!background) demoUpdate.offered = true;
    return demoUpdate.offered
      ? { available: true, version: demoNextVersion(), notes: null, skipped: false, should_prompt: false }
      : { available: false, version: null, notes: null, skipped: false, should_prompt: false };
  },
  async recordUpdatePrompt(): Promise<void> {},
  async recordAppUpdateCheck(): Promise<void> {},
  async skipAppUpdate(): Promise<void> {},
  async installAppUpdate(): Promise<void> {
    // Play the download, then explain why nothing installs: the real app
    // would restart into the new version here.
    const total = 18_400_000;
    const steps = 20;
    for (let step = 1; step <= steps; step++) {
      await delay(90);
      const payload: UpdateProgressPayload = {
        phase: "progress",
        downloaded: Math.round((total * step) / steps),
        content_length: total,
      };
      for (const handler of demoUpdate.progressHandlers) handler(payload);
    }
    await delay(300);
    throw { message: demoInstallMessage() };
  },
  async openAppDownload(): Promise<void> {},
  async requestBatteryExemption(): Promise<void> {},
  async openNetworkSettings(): Promise<void> {},
  async openVpnSettings(): Promise<void> {},
  async exportCoreLog(): Promise<"saved" | "cancelled"> {
    await delay();
    saveTextFile(
      coreLogExportFilename(new Date()),
      "# ice-box Live Demo core log (sing-box warnings and errors)\n# no log yet\n",
      "text/plain",
    );
    return "saved";
  },
  async listenAppUpdateProgress(
    handler: (payload: UpdateProgressPayload) => void,
  ): Promise<() => void> {
    demoUpdate.progressHandlers.add(handler);
    return () => {
      demoUpdate.progressHandlers.delete(handler);
    };
  },
  async setTrayLanguage(): Promise<void> {},
  async setTrayUpdateAvailable(): Promise<void> {},
  async listNodes(): Promise<NodeInfo[]> {
    await delay();
    const favorites = activeFavorites();
    return activeNodes().map((node) => {
      const rank = favorites.indexOf(node.tag);
      return {
        ...node,
        favorite: rank >= 0,
        favorite_rank: rank >= 0 ? rank : null,
      };
    });
  },
  async setSelectedNode(tag: string): Promise<void> { settings.selected_tag = tag; await delay(); },
  async setNodeFavorite(tag: string, favorite: boolean): Promise<void> {
    await delay();
    const id = activeSubscription()?.id;
    if (!id) return;
    const next = (favoritesBySubscription[id] ?? []).filter((item) => item !== tag);
    if (favorite) next.unshift(tag);
    if (next.length > 0) favoritesBySubscription[id] = next;
    else delete favoritesBySubscription[id];
  },
  async setGroupSelection(): Promise<GroupSelectionResponse> {
    await delay();
    return { selected_tag: settings.selected_tag ?? null };
  },
  async testNodeDelay(tag: string): Promise<DelayTestResponse> { await delay(300); return { tag, delay_ms: 42 + Math.floor(Math.random() * 90) }; },
  async getTrafficSnapshot(): Promise<TrafficSnapshot> {
    await delay();
    if (isCaptureMode()) {
      const up = 240_200;
      const down = 1_380_000;
      return {
        points: Array.from({ length: 24 }, (_, index) => ({
          t: CAPTURE_NOW - (23 - index) * 2500,
          up: up * (0.55 + (index % 5) / 10),
          down: down * (0.58 + (index % 6) / 10),
        })),
        latest: { up, down },
        peak: { up: up * 1.2, down: down * 1.15 },
      };
    }
    trafficTick += 1;
    const up = running ? 180_000 + (trafficTick % 5) * 22_000 : 0;
    const down = running ? 1_300_000 + (trafficTick % 7) * 75_000 : 0;
    return { points: Array.from({ length: 24 }, (_, index) => ({ t: Date.now() - (23 - index) * 2500, up: up * (0.55 + (index % 5) / 10), down: down * (0.58 + (index % 6) / 10) })), latest: { up, down }, peak: { up: up * 1.2, down: down * 1.15 } };
  },
  async getTrafficSince(cursor?: number | null): Promise<TrafficDelta> {
    const snap = await this.getTrafficSnapshot();
    const points = cursor == null ? snap.points : snap.points.filter((p) => p.t > cursor);
    return {
      generation: 1,
      cursor: snap.points[snap.points.length - 1]?.t ?? null,
      points,
      latest: snap.latest,
      peak: snap.peak,
    };
  },
  async listenCoreStatusChanged(): Promise<() => void> {
    return () => {};
  },
  async listenStateChanged(_handler: () => void): Promise<() => void> {
    return () => {};
  },
  async listenWindowHidden(): Promise<() => void> {
    return () => {};
  },
  async listenWindowShown(): Promise<() => void> {
    return () => {};
  },
  async listenTrayUpdateClick(): Promise<() => void> {
    return () => {};
  },
  async listenTrafficSample(): Promise<() => void> {
    return () => {};
  },
  async stop(): Promise<void> { await delay(180); running = false; },
  async stopSystemProxy(): Promise<void> { await delay(180); running = false; },
  async recoverTun(): Promise<UiMessage[]> { await delay(); return []; },
  async installHelper(): Promise<void> { await delay(); },
  async uninstallHelper(): Promise<void> { await delay(); },
  async ensureTunElevation(): Promise<void> { await delay(); },
  async removeTunElevation(): Promise<void> { await delay(); },
  async listConnections(): Promise<ConnectionsResponse> {
    await delay(40);
    return demoConnections();
  },
  async getConnectionStats(): Promise<ConnectionStats> {
    await delay(40);
    return demoConnectionStats();
  },
  async closeConnection(id: string): Promise<void> {
    await delay(40);
    closeDemoConnections((live) => live.id === id);
  },
  async closeAllConnections(): Promise<void> {
    await delay(120);
    closeDemoConnections(() => true);
  },
  async getRuntimeConfig(): Promise<string> { return JSON.stringify({ route: { final: LOS_ANGELES_NODE } }, null, 2); },
  async revealDataDir(): Promise<void> {},
  async openProjectPage(): Promise<void> {
    window.open("https://github.com/yilong-musk/ice-box", "_blank", "noopener");
  },
  async copyProxyCommand(): Promise<void> { await delay(); },
  async openProxyTerminal(): Promise<void> { await delay(); },
  async setProxyMode(mode: ProxyMode): Promise<void> { settings.proxy_mode = mode; await delay(120); },
  async listApps(): Promise<InstalledApp[]> { return []; },
  async setAppProxy(_packageName: string, _mode: AppProxyMode): Promise<void> {},
  async listSubscriptions(): Promise<SubscriptionMeta[]> { await delay(); return [...subscriptions]; },
  async addSubscription(url: string, name?: string, autoUpdate = false, interval: SubscriptionAutoUpdateInterval = "one_hour"): Promise<SubscriptionMeta> {
    await delay(180);
    const sub: SubscriptionMeta = {
      id: `demo-${++subscriptionSequence}`,
      name: name || "Imported profile",
      url,
      active: false,
      format: "Clash",
      node_count: 0,
      group_count: 0,
      rule_count: 0,
      has_dns: false,
      parse_warnings: [],
      last_updated: new Date(demoNowMs()).toISOString(),
      last_error: null,
      etag: null,
      last_modified: null,
      userinfo: null,
      provider_info: [],
      auto_update: autoUpdate,
      auto_update_interval: interval,
      source: "remote",
    };
    subscriptions.push(sub);
    return sub;
  },
  async importSubscriptionFile(content: string, name?: string): Promise<SubscriptionMeta> {
    await delay(180);
    const trimmed = content.trim();
    if (!trimmed.startsWith("{") || (!trimmed.includes("\"outbounds\"") && !trimmed.includes("\"endpoints\""))) {
      throw { code: "sub.parse_failed", message: "invalid sing-box subscription: not a sing-box configuration" };
    }
    const sub: SubscriptionMeta = {
      id: `demo-${++subscriptionSequence}`,
      name: name || "Imported file",
      url: "",
      active: false,
      format: "sing_box",
      node_count: 0,
      group_count: 0,
      rule_count: 0,
      has_dns: false,
      parse_warnings: [],
      last_updated: new Date(demoNowMs()).toISOString(),
      last_error: null,
      etag: null,
      last_modified: null,
      userinfo: null,
      provider_info: [],
      auto_update: false,
      auto_update_interval: null,
      source: "file",
    };
    subscriptions.push(sub);
    return sub;
  },
  async removeSubscription(id: string): Promise<{ ok: boolean }> {
    await delay();
    const index = subscriptions.findIndex((sub) => sub.id === id);
    if (index >= 0) subscriptions.splice(index, 1);
    delete favoritesBySubscription[id];
    return { ok: true };
  },
  async updateSubscription(id: string): Promise<SubscriptionMeta> {
    await delay(220);
    const sub = subscriptions.find((item) => item.id === id) ?? subscriptions[0];
    sub.last_updated = new Date(demoNowMs()).toISOString();
    sub.last_error = null;
    return sub;
  },
  async setSubscriptionActive(id: string, active: boolean): Promise<SubscriptionMeta> {
    await delay();
    const sub = subscriptions.find((item) => item.id === id) ?? subscriptions[0];
    // A profile switch activates exactly one subscription.
    if (active) {
      for (const item of subscriptions) item.active = item.id === sub.id;
      // Keep the selection inside the newly active profile's node list.
      const nextNodes = nodesBySubscription[sub.id];
      if (nextNodes && !nextNodes.some((node) => node.tag === settings.selected_tag)) {
        settings.selected_tag = nextNodes[0]?.tag ?? null;
      }
    } else {
      sub.active = false;
    }
    return sub;
  },
  async setSubscriptionAutoUpdate(id: string, autoUpdate: boolean, interval: SubscriptionAutoUpdateInterval): Promise<SubscriptionMeta> { await delay(); const sub = subscriptions.find((item) => item.id === id) ?? subscriptions[0]; sub.auto_update = autoUpdate; sub.auto_update_interval = interval; return sub; },
  async subscriptionShare(id: string, kind: "url" | "singbox"): Promise<string> {
    await delay();
    const sub = subscriptions.find((item) => item.id === id) ?? subscriptions[0];
    if (kind === "url") return sub.url;
    return demoSingboxConfig();
  },
  async copySubscriptionShare(id: string, kind: "url" | "singbox"): Promise<void> {
    await delay();
    const sub = subscriptions.find((item) => item.id === id) ?? subscriptions[0];
    await copyText(kind === "url" ? sub.url : demoSingboxConfig());
  },
  async exportSubscriptionSingbox(id: string, name: string): Promise<"saved" | "cancelled"> {
    await delay();
    const sub = subscriptions.find((item) => item.id === id) ?? subscriptions[0];
    saveTextFile(singboxExportFilename(name || sub.name), demoSingboxConfig());
    return "saved";
  },
  async getRuleOverview(): Promise<RuleOverview> {
    await delay();
    return {
      total: ruleRows.length,
      disabled: ruleRows.filter((row) => row.disabled).length,
      custom: ruleRows.filter((row) => row.custom).length,
      // The backend counts route.rule_set definitions; the demo defines one
      // per distinct set its rules reference.
      rule_sets: new Set(ruleRows.flatMap((row) => (row.rule_type === "rule_set" ? [String(row.rule.rule_set)] : []))).size,
      types: [...new Set(ruleRows.map((row) => row.rule_type))].map((rule_type) => ({ rule_type, count: ruleRows.filter((row) => row.rule_type === rule_type).length })),
    };
  },
  async getRuleSetStatus(): Promise<RuleSetStatus[]> {
    await delay();
    return demoRuleSetStatus();
  },
  async refreshRuleSets(): Promise<RuleSetStatus[]> {
    await delay(600);
    const now = Math.floor(Date.now() / 1000);
    return demoRuleSetStatus().map((set) =>
      set.state === "downloaded" ? { ...set, checked_at: now } : set,
    );
  },
  async listRules(req: ListRulesRequest): Promise<ListRulesResponse> {
    await delay();
    const keyword = req.keyword?.toLowerCase() ?? "";
    // Same filters as the backend: type, disabled ("all" | "disabled" | "enabled"), custom, keyword.
    const filtered = visibleRuleRows().filter((row) =>
      (!req.type || row.rule_type === req.type)
      && (req.disabled !== "disabled" || row.disabled)
      && (req.disabled !== "enabled" || !row.disabled)
      && (req.custom === undefined || req.custom === null || row.custom === req.custom)
      && JSON.stringify(row.rule).toLowerCase().includes(keyword));
    return { total: filtered.length, offset: req.offset, limit: req.limit, items: filtered.slice(req.offset, req.offset + req.limit) };
  },
  async setRuleDisabled(fingerprint: string, disabled: boolean): Promise<{ ok: boolean; disabled: boolean }> { const row = ruleRows.find((item) => item.fingerprint === fingerprint); if (row) row.disabled = disabled; return { ok: true, disabled }; },
  async addCustomRule(): Promise<{ ok: boolean; fingerprint: string }> { return { ok: true, fingerprint: "demo-custom-rule" }; },
  async updateCustomRule(fingerprint: string): Promise<{ ok: boolean; fingerprint: string }> { return { ok: true, fingerprint }; },
  async removeCustomRule(): Promise<{ ok: boolean }> { return { ok: true }; },
  async getMcpStatus(): Promise<McpStatus> { await delay(); return demoMcpStatus(); },
  async setMcpEnabled(enabled: boolean): Promise<McpStatus> {
    await delay();
    mcpEnabled = enabled;
    mcpRunning = enabled;
    return demoMcpStatus();
  },
  async restartMcp(): Promise<McpStatus> {
    await delay(180);
    mcpRunning = mcpEnabled;
    return demoMcpStatus();
  },
} satisfies ApiContract;

/** Demo rule-set status: one entry per set the demo rules reference. */
function demoRuleSetStatus(): RuleSetStatus[] {
  const day = 24 * 60 * 60;
  const now = Math.floor(Date.now() / 1000);
  const tags = [
    ...new Set(
      ruleRows.flatMap((row) =>
        row.rule_type === "rule_set" ? [String(row.rule.rule_set)] : [],
      ),
    ),
  ].sort();
  return tags.map((tag, index): RuleSetStatus =>
    index % 3 === 2
      ? { tag, source: "download", state: "bundled", url: `https://example.com/rules/${tag}.srs` }
      : {
          tag,
          source: "download",
          state: "downloaded",
          url: `https://example.com/rules/${tag}.srs`,
          updated_at: now - 2 * day,
          checked_at: now - 3600,
          items: 1200 + index * 731,
        },
  );
}
