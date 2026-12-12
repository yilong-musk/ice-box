// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { usePaneVisible } from "@/lib/paneVisibility";
import { Copy, Maximize2, Power, ScanLine, Terminal } from "lucide-react";
import {
  api,
  formatInvokeError,
  formatUiMessage,
  type AppSettings,
  type CoreState,
  type NodeInfo,
  type ProxyMode,
  type StatusResponse,
} from "../api/client";
import { isPhoneShell } from "@platform/shell";
import { Nodes } from "./Nodes";
import { EmptyState } from "../components/EmptyState";
import { ErrorAlert, WarnAlert } from "../components/StatusAlert";
import { useGenerationGuard } from "../lib/generationGuard";
import { RUNTIME_STATUS_FALLBACK_MS, useRuntimeStore } from "../lib/runtimeStore";
import {
  nodesEqual,
  nodesSnapshotRevision,
  readNodesSnapshot,
  subscribeNodesSnapshot,
} from "../lib/nodes";
import { MemoryCard } from "../components/MemoryCard";
import { TrafficChart } from "../components/TrafficChart";
import { ConnectionStatsCard } from "../components/ConnectionStatsCard";
import { SubscriptionQrScreen } from "../components/SubscriptionQrScreen";
import { TitlebarActions } from "../components/TitlebarActions";
import type { ScannedSubscription } from "../lib/subscriptionQr";
import { ProxyModePicker } from "../components/ProxyModePicker";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardAction,
  CardContent,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  Item,
  ItemDescription,
  ItemGroup,
  ItemSeparator,
  ItemTitle,
} from "@/components/ui/item";
import { Switch } from "@/components/ui/switch";
import { TunInstallDialog, useTunInstallDialog } from "../components/TunInstallDialog";
import { LandingMap, type LandingMapState } from "@/components/LandingMap";
import { LandingMapDialog } from "@/components/LandingMapDialog";
import { cn } from "@/lib/utils";
import { countryFlagEmoji } from "../lib/flagEmoji";
import { t, useLanguagePreference, type MessageKey } from "../lib/i18n";
import { resolveShellProxyEndpoint } from "../lib/shellProxy";
import { useTransient } from "../lib/transient";

type Props = {
  onBusyChange?: (busy: boolean) => void;
  onNavigate?: (tab: "subs" | "connections") => void;
  /** A phone-home scan. The subscriptions page imports it. */
  onSubscriptionScan?: (scan: ScannedSubscription) => void;
  /** Website demo album result. Installed apps leave this unset. */
  demoAlbumScan?: ScannedSubscription;
  /** When false the page stays mounted but stops polling. */
  active?: boolean;
  /** Reports fresh status up to App so the global poll can be skipped while
   * this page is the active tab. */
  onStatus?: (status: StatusResponse) => void;
};

type TunnelStatus = NonNullable<StatusResponse["tunnel_status"]>;

/** Phone VPN state line: label and dot colour per tunnel status. */
const VPN_STATE: Record<TunnelStatus, { labelKey: MessageKey; dotClassName: string }> = {
  connected: { labelKey: "home.vpnState.connected", dotClassName: "bg-ok" },
  connecting: { labelKey: "home.vpnState.connecting", dotClassName: "animate-pulse bg-warn" },
  disconnecting: { labelKey: "home.vpnState.disconnecting", dotClassName: "animate-pulse bg-warn" },
  error: { labelKey: "home.vpnState.error", dotClassName: "bg-destructive" },
  stopped: { labelKey: "home.vpnState.disconnected", dotClassName: "bg-muted-foreground/40" },
};

/** Header badge while the service is up. `off` is the service-stopped look. */
const EXIT_BADGE = {
  ok: { badge: "bg-ok/12 text-ok dark:bg-ok/18", dot: "bg-ok" },
  down: {
    badge: "bg-destructive/10 text-destructive dark:bg-destructive/20",
    dot: "bg-destructive",
  },
  probing: { badge: "bg-warn/12 text-warn dark:bg-warn/18", dot: "animate-pulse bg-warn" },
  off: { badge: "text-muted-foreground", dot: "bg-muted-foreground/45" },
} as const;

const EXIT_TITLE = {
  ok: "home.exit.ok",
  down: "home.exit.down",
  probing: "home.exit.probing",
} as const satisfies Record<string, MessageKey>;

const GROUP_TYPES = ["selector", "urltest", "fallback", "loadbalance"];

function formatOutbound(tag: string, nodes: NodeInfo[]): string {
  const node = nodes.find((n) => n.tag === tag);
  if (!node) return tag;
  if (GROUP_TYPES.includes(node.outbound_type) && node.group_now) {
    return t("home.outboundGroupNow", { tag: node.tag, now: node.group_now });
  }
  return t("home.outboundTyped", {
    tag: node.tag,
    type: node.outbound_type,
  });
}

function formatSelectedOutbound(outbound: {
  tag: string;
  outbound_type: string;
  group_now: string | null;
}): string {
  if (GROUP_TYPES.includes(outbound.outbound_type) && outbound.group_now) {
    return t("home.outboundGroupNow", { tag: outbound.tag, now: outbound.group_now });
  }
  return t("home.outboundTyped", {
    tag: outbound.tag,
    type: outbound.outbound_type,
  });
}

/** Structural equality for plain JSON values. Key order does not matter. */
function jsonEqual(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) {
    return false;
  }
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
      if (!jsonEqual(a[i], b[i])) return false;
    }
    return true;
  }
  const left = a as Record<string, unknown>;
  const right = b as Record<string, unknown>;
  const keys = Object.keys(left);
  if (keys.length !== Object.keys(right).length) return false;
  for (const key of keys) {
    if (!Object.prototype.hasOwnProperty.call(right, key)) return false;
    if (!jsonEqual(left[key], right[key])) return false;
  }
  return true;
}

/** Keep the current object when a re-read returns the same content, so a
 * poll or tab reactivation does not re-render Home for nothing. Settings are
 * small plain JSON. */
function keepIfSame<T>(prev: T | null, next: T): T {
  return prev != null && jsonEqual(prev, next) ? prev : next;
}

export function Home({
  onBusyChange,
  onNavigate,
  onSubscriptionScan,
  demoAlbumScan,
  active = true,
  onStatus,
}: Props) {
  useLanguagePreference();
  const phone = isPhoneShell();
  const { nextGeneration, isStale } = useGenerationGuard();
  const runtime = useRuntimeStore();
  const runtimeRef = useRef(runtime);
  runtimeRef.current = runtime;
  const pollGenRef = useRef(0);
  const [status, setStatus] = useState<StatusResponse | null>(null);
  const [nodes, setNodes] = useState<NodeInfo[]>([]);
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [selectedTag, setSelectedTag] = useState<string>("");
  const [proxyMode, setProxyMode] = useState<ProxyMode>("rule");
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const [modeBusy, setModeBusy] = useState(false);
  const [landingMapOpen, setLandingMapOpen] = useState(false);
  /** Optimistic TUN-toggle state while a settings save is in flight. Cleared
   * when fresh status arrives so the control snaps back on failure. */
  const [tunOverride, setTunOverride] = useState<boolean | null>(null);
  const tunInstall = useTunInstallDialog(onInstallHelperThenEnableTun);
  /** The helper dialog was opened from the power button (start the service
   * after the install/update), not from the TUN switch. */
  const tunInstallStartServiceRef = useRef(false);
  const modeBusyRef = useRef(false);
  const pendingRef = useRef(false);
  /** One settings write is in flight (TUN or Allow LAN). Polls and the other
   * controls wait it out. */
  const settingsSaveRef = useRef(false);
  const [settingsSaving, setSettingsSaving] = useState(false);
  /** Optimistic Allow LAN state while a settings save is in flight. */
  const [lanOverride, setLanOverride] = useState<boolean | null>(null);
  const [homeScannerOpen, setHomeScannerOpen] = useState(false);
  const activeRef = useRef(active);
  const settingsRef = useRef<AppSettings | null>(null);
  const [copiedCliProxy, flashCopiedCliProxy] = useTransient(false);
  const statusRef = useRef<StatusResponse | null>(null);
  /** Wall time of the latest node-list snapshot. Compared with `sampled_at_ms`. */
  const snapWallRef = useRef(0);
  const homeActiveChainRef = useRef(Promise.resolve());
  const homePanelRef = useRef<HTMLDivElement>(null);

  const noteStatus = useCallback((next: StatusResponse) => {
    statusRef.current = next;
    setStatus(next);
    onStatus?.(next);
  }, [onStatus]);

  const refresh = useCallback(
    async (
      pollGen?: number,
      opts?: { settings?: boolean; status?: boolean },
    ) => {
      const gen = pollGen ?? pollGenRef.current;
      const startedRevision = nodesSnapshotRevision();
      const wantSettings = opts?.settings === true || settingsRef.current === null;
      const wantStatus = opts?.status !== false;
      try {
        const statusPromise = wantStatus
          ? api.getStatus()
          : Promise.resolve(null);
        const settingsPromise = wantSettings
          ? api.getSettings()
          : Promise.resolve(null);
        const [s, nextSettings] = await Promise.all([
          statusPromise,
          settingsPromise,
        ]);
        if (gen !== pollGenRef.current || !activeRef.current) return;

        // A node switch may land while this fetch is in flight. Keep the
        // snapshot selection instead of regressing to stale settings.
        const snap = readNodesSnapshot();
        if (nodesSnapshotRevision() !== startedRevision && snap) {
          if (nextSettings) {
            settingsRef.current = {
              ...nextSettings,
              selected_tag: snap.selectedTag,
            };
            const merged = settingsRef.current;
            setSettings((prev) => keepIfSame(prev, merged));
            setProxyMode(nextSettings.proxy_mode);
          }
          if (s) noteStatus(s);
          if (!settingsSaveRef.current) {
            setTunOverride(null);
            setLanOverride(null);
          }
          setError(null);
          return;
        }

        if (s) noteStatus(s);
        if (!nextSettings && !settingsRef.current) return;
        if (nextSettings) {
          settingsRef.current = nextSettings;
          setSettings((prev) => keepIfSame(prev, nextSettings));
          setProxyMode(nextSettings.proxy_mode);
        }
        if (!settingsSaveRef.current) {
          setTunOverride(null);
          setLanOverride(null);
        }
        setError(null);
      } catch (e) {
        // Mode switch / power toggle reloads the core; ignore poll failures mid-flight.
        if (
          gen === pollGenRef.current &&
          activeRef.current &&
          !modeBusyRef.current &&
          !pendingRef.current &&
          !settingsSaveRef.current
        ) {
          setError(formatInvokeError(e));
        }
      }
    },
    [noteStatus, phone],
  );

  useEffect(() => {
    return subscribeNodesSnapshot((snap) => {
      if (!snap) return;
      snapWallRef.current = Date.now();
      setSelectedTag((prev) => (prev === snap.selectedTag ? prev : snap.selectedTag));
      // The snapshot is the full node list. Home only needs the selected row,
      // without its member list, to label an in-flight switch.
      setNodes((prev) => {
        const node = snap.nodes.find((item) => item.tag === snap.selectedTag);
        const next = node
          ? [
              {
                tag: node.tag,
                outbound_type: node.outbound_type,
                group_now: node.group_now ?? null,
                group_all: null,
              },
            ]
          : [];
        return nodesEqual(prev, next) ? prev : next;
      });
      const current = settingsRef.current;
      if (current && current.selected_tag !== snap.selectedTag) {
        settingsRef.current = { ...current, selected_tag: snap.selectedTag };
      }
    });
  }, []);

  useEffect(() => {
    if (!runtime?.status) return;
    noteStatus(runtime.status);
    if (!settingsSaveRef.current) {
      setTunOverride(null);
      setLanOverride(null);
    }
  }, [runtime?.status, noteStatus]);

  // The tray menu can start/stop the service and switch the routing mode while
  // this page is on screen. The settings (mode) are otherwise read only on
  // mount, so re-read them here instead of waiting for the fallback poll; the
  // shared store covers status. A local action in flight owns the controls, and
  // its own trailing refresh converges.
  useEffect(() => {
    if (typeof api.listenStateChanged !== "function") return;
    let cancelled = false;
    let unlisten = () => {};
    void api
      .listenStateChanged(() => {
        // A hidden Home stays mounted with its listeners; it re-reads on return.
        if (!activeRef.current) return;
        if (pendingRef.current || modeBusyRef.current || settingsSaveRef.current) {
          return;
        }
        pollGenRef.current += 1;
        void refresh(pollGenRef.current, {
          settings: true,
          status: runtimeRef.current == null,
        });
      })
      .then((off) => {
        if (cancelled) off();
        else unlisten = off;
      });
    return () => {
      cancelled = true;
      unlisten();
    };
  }, [refresh]);

  useEffect(() => {
    activeRef.current = active;
    let cancelled = false;
    const markHome = (visible: boolean) => {
      if (typeof api.setHomeActive !== "function") return;
      homeActiveChainRef.current = homeActiveChainRef.current.then(async () => {
        try {
          await api.setHomeActive(visible);
        } catch {
          // The website demo has no live group cache. Status still carries the exit.
        }
      });
    };
    markHome(active);
    void (async () => {
      await homeActiveChainRef.current;
      if (cancelled) return;
      pollGenRef.current += 1;
      if (!active) return;
      const gen = pollGenRef.current;
      const shareStatus = runtimeRef.current != null;
      if (shareStatus) {
        await runtimeRef.current?.refreshStatus();
        if (cancelled || gen !== pollGenRef.current) return;
      }
      void refresh(gen, { settings: true, status: !shareStatus });
    })();
    // A hidden Home stays mounted (App.tsx KeptPane) and does not poll.
    const id = active
      ? window.setInterval(() => {
          if (pendingRef.current || modeBusyRef.current || settingsSaveRef.current) {
            return;
          }
          if (document.visibilityState === "hidden") return;
          const rt = runtimeRef.current;
          if (rt && !rt.visible) return;
          pollGenRef.current += 1;
          void refresh(pollGenRef.current, { status: rt == null });
        }, RUNTIME_STATUS_FALLBACK_MS)
      : 0;
    return () => {
      cancelled = true;
      activeRef.current = false;
      pollGenRef.current += 1;
      window.clearInterval(id);
      markHome(false);
    };
  }, [active, refresh]);

  // The page stays mounted while another tab is shown (the tray can switch
  // tabs). Do not leave its install dialog open over that tab: the dialog is
  // portaled outside the pane, so close it in the frame the pane hides
  // (`paneVisible`) rather than when the deferred `active` catches up.
  const paneVisible = usePaneVisible();
  const setTunInstallOpen = tunInstall.setOpen;
  useLayoutEffect(() => {
    if (!active || !paneVisible) setTunInstallOpen(false);
  }, [active, paneVisible, setTunInstallOpen]);

  const core: CoreState | undefined = status?.core;
  const tunTransitioning =
    status?.tun_status === "preparing" || status?.tun_status === "stopping";
  const busy =
    pending ||
    status?.refresh_pending === true ||
    core?.status === "starting" ||
    core?.status === "stopping" ||
    tunTransitioning;

  useEffect(() => {
    onBusyChange?.(busy);
  }, [busy, onBusyChange]);

  async function run(action: () => Promise<void>) {
    if (settingsSaveRef.current || modeBusyRef.current) return;
    // Invalidate in-flight poll so mid-start API misses cannot flash a red error.
    pollGenRef.current += 1;
    runtime?.bumpGeneration();
    pendingRef.current = true;
    setPending(true);
    setError(null);
    try {
      await action();
      pollGenRef.current += 1;
      await refresh();
    } catch (e) {
      const message = formatInvokeError(e);
      pollGenRef.current += 1;
      await refresh();
      setError(message);
    } finally {
      pendingRef.current = false;
      setPending(false);
    }
  }

  /** One settings write for the Home switches. The save reloads the core, so
   * polls and the other controls wait until the trailing refresh settles.
   * Optimistic switch state lives in the overrides and is dropped here. */
  async function persistSettings(action: () => Promise<void>) {
    if (settingsSaveRef.current || pendingRef.current || modeBusyRef.current) return;
    pollGenRef.current += 1;
    runtime?.bumpGeneration();
    settingsSaveRef.current = true;
    setSettingsSaving(true);
    setError(null);
    try {
      await action();
      pollGenRef.current += 1;
      await refresh(undefined, { settings: true });
    } catch (e) {
      const message = formatInvokeError(e);
      pollGenRef.current += 1;
      await refresh(undefined, { settings: true });
      setError(message);
    } finally {
      settingsSaveRef.current = false;
      setSettingsSaving(false);
      setTunOverride(null);
      setLanOverride(null);
    }
  }

  async function onSetMode(mode: ProxyMode) {
    if (mode === proxyMode || settingsSaveRef.current || pendingRef.current) return;
    const gen = nextGeneration();
    // Invalidate in-flight poll so a mid-reload sample cannot flash a red error.
    pollGenRef.current += 1;
    runtime?.bumpGeneration();
    modeBusyRef.current = true;
    setModeBusy(true);
    setError(null);
    setProxyMode(mode);
    try {
      await api.setProxyMode(mode);
      pollGenRef.current += 1;
      await refresh(undefined, { settings: true });
    } catch (e) {
      if (isStale(gen)) return;
      const message = formatInvokeError(e);
      pollGenRef.current += 1;
      await refresh(undefined, { settings: true });
      setError(message);
    } finally {
      if (!isStale(gen)) {
        modeBusyRef.current = false;
        setModeBusy(false);
      }
    }
  }

  // Core follows the app; this control toggles whichever capture backend is
  // active (system proxy or TUN, `docs/tun.md`) — the frontend never chooses.
  const running = core?.status === "running";
  const proxyAvailable = status?.system_proxy_available !== false;
  const proxyLive = status?.system_proxy_applied === true;
  const proxyRecorded = status?.system_proxy_recorded === true;
  const tunActive = status?.traffic_capture === "tun";
  // Windows hides the TUN controls entirely (gate blocked upstream): the
  // configured/active TUN states can never drive the power control there.
  const tunUiHidden = status?.tun_ui_hidden === true;
  const configuredTun =
    status?.configured_tun === true && !tunUiHidden;
  const tunAvailable = status?.tun_available === true && !tunUiHidden;
  // When TUN is the configured backend but the platform gate is pending /
  // failed, the button stays disabled and the unavailable reason is shown
  // (`docs/tun.md`: the setting remains a desired value, never a misleading state).
  const canEnableProxy =
    !busy &&
    !settingsSaving &&
    !proxyLive &&
    !tunActive &&
    status?.tun_status !== "recovery_required" &&
    (configuredTun ? tunAvailable : proxyAvailable);
  const canDisableProxy =
    !busy && !settingsSaving && running && (proxyRecorded || (tunActive && tunAvailable));
  // Treat live or on-disk recorded as "on" so out-of-sync can still restore.
  const proxyOn = proxyLive || (proxyRecorded && running) || tunActive;
  const canToggleProxy = proxyOn ? canDisableProxy : canEnableProxy;
  const statusOutbound = status?.selected_outbound ?? null;
  // A selection that lands while a sample is in flight keeps the line. A later
  // sample (the tray, or the next poll) replaces it once its timestamp is newer.
  const snapshotWins =
    nodes.length > 0 &&
    selectedTag !== "" &&
    snapWallRef.current > (status?.sampled_at_ms ?? 0) &&
    selectedTag !== (statusOutbound?.tag ?? "");
  const hasNodes = snapshotWins
    ? true
    : status?.has_nodes === true || statusOutbound != null;
  const currentNodeLabel = !hasNodes
    ? running
      ? t("home.outboundDirect")
      : t("common.dash")
    : snapshotWins && selectedTag
      ? formatOutbound(selectedTag, nodes)
      : statusOutbound
        ? formatSelectedOutbound(statusOutbound)
        : t("common.dash");
  // A snapshot that just changed the selection still carries the previous
  // sample's landing address. Hide it until status catches up.
  const landingIp = snapshotWins ? null : statusOutbound?.landing_ip;
  const landingCountry = snapshotWins ? null : statusOutbound?.landing_country;
  const originIp = snapshotWins ? null : statusOutbound?.origin_ip;
  const originCountry = snapshotWins ? null : statusOutbound?.origin_country;
  const landingFlag = landingIp ? countryFlagEmoji(landingCountry) : null;
  // Landing probe: the exit IP and region a destination sees, measured
  // through the mixed inbound (`probe_exit_ip`). Desktop shows that IP on
  // this card. The selected node is the phone shell's current-node row.
  const probeEnabled = settings?.probe_exit_ip !== false;
  const landingPending = running && probeEnabled && !landingIp;
  // While probing is on, the header badge follows the exit. A fresh selection
  // hides the previous address, so it reads as in flight until status catches up.
  const exitHealth: "ok" | "down" | "probing" | null =
    !running || !probeEnabled
      ? null
      : snapshotWins || statusOutbound?.landing_probe === "probing"
        ? "probing"
        : landingIp || statusOutbound?.landing_probe === "ok"
          ? "ok"
          : statusOutbound?.landing_probe === "down"
            ? "down"
            : statusOutbound
              ? "probing"
              : null;
  // A miss has no address, same as a probe still in flight. The probe result
  // separates them; `landingPending` alone would leave a miss on "probing".
  const landingDown = exitHealth === "down";
  const landingMapState: LandingMapState = landingIp
    ? "located"
    : !probeEnabled
      ? "off"
      : landingDown
        ? "down"
        : landingPending
          ? "probing"
          : "idle";
  const outboundRows: {
    label: string;
    value: string;
    valueClassName?: string;
    testId?: string;
  }[] = [
    {
      label: t("home.outbound.ip"),
      value: landingIp
        ? landingFlag
          ? `${landingFlag} ${landingIp}`
          : landingIp
        : !probeEnabled
          ? t("home.landing.off")
          : landingDown
            ? t("home.landing.down")
            : landingPending
              ? t("home.landing.probing")
              : t("common.dash"),
      valueClassName: landingIp
        ? "font-mono tabular-nums"
        : landingDown
          ? "text-destructive"
          : "text-muted-foreground",
      testId: "home-outbound-ip",
    },
  ];

  const tunCardVisible =
    !tunUiHidden &&
    (phone
      ? configuredTun && !tunActive && !tunAvailable
      : proxyAvailable || configuredTun || tunActive);
  const tunnel = status?.tunnel_status ?? "stopped";
  const vpnActive =
    tunnel === "connected" ||
    tunnel === "connecting" ||
    tunnel === "disconnecting";
  const vpnConnected = tunnel === "connected";
  const vpnState = VPN_STATE[tunnel] ?? VPN_STATE.stopped;

  function onToggleProxy() {
    if (settingsSaveRef.current) return;
    if (phone) {
      void run(() => (vpnActive ? api.stop() : api.start()));
      return;
    }
    if (proxyOn) {
      void run(() => api.stopSystemProxy());
      return;
    }
    // Starting TUN with a missing or stale helper would fail in the backend;
    // run the install/update flow first, then start the service.
    if (
      configuredTun &&
      status?.helper_supported === true &&
      (status?.helper_installed !== true || status?.helper_stale === true)
    ) {
      tunInstallStartServiceRef.current = true;
      tunInstall.setOpen(true);
      return;
    }
    void run(() => api.start());
  }

  async function onCopyCliProxy() {
    const endpoint = resolveShellProxyEndpoint(settings, {
      host: core?.inbound_host ?? null,
      port: core?.inbound_port ?? null,
    });
    if (!endpoint) return;
    setError(null);
    try {
      // Rust builds the one-liner and owns the clipboard, so the text cannot
      // drift from the env an opened terminal gets.
      await api.copyProxyCommand();
    } catch (err) {
      setError(formatInvokeError(err));
      return;
    }
    flashCopiedCliProxy(true, 2000);
  }

  async function onOpenCliProxy() {
    setError(null);
    try {
      await api.openProxyTerminal();
    } catch (err) {
      setError(formatInvokeError(err));
    }
  }

  /** Persist the TUN desire. The backend save path switches system proxy ↔
   * TUN transactionally while the proxy service is running and rolls back on
   * failure; with the service off it only records the next-start desire. */
  async function applyTunDesire(enabled: boolean) {
    await api.saveSettings({
      tun: { enabled },
    });
  }

  /** Allow LAN is the mixed-inbound bind. The settings save path applies it. */
  function onToggleAllowLan(enabled: boolean) {
    if (!settings || settingsSaveRef.current) return;
    setLanOverride(enabled);
    void persistSettings(() => api.saveSettings({ allow_lan: enabled }));
  }

  /** TUN setting switch on the home page. Enabling without an authorized
   * helper guides the user through install first. The save path applies the
   * live backend switch (same as Settings). */
  function onToggleTunSetting(enabled: boolean) {
    if (!settings || settingsSaveRef.current) return;
    setTunOverride(enabled);
    void persistSettings(() => applyTunDesire(enabled));
  }

  function onInstallHelperThenEnableTun() {
    if (!settings || settingsSaveRef.current) return;
    const startService = tunInstallStartServiceRef.current;
    tunInstallStartServiceRef.current = false;
    void persistSettings(async () => {
      await api.installHelper();
      if (startService) {
        await api.saveSettings({
          tun: { enabled: true },
        });
        await api.start();
        return;
      }
      await applyTunDesire(true);
    });
  }

  /** Fallback offered after a TUN failure (`docs/tun.md`): disable the TUN
   * setting, then start the system proxy. Only offered when no TUN
   * resource is active and cleanup is not uncertain. */
  function onFallbackToSystemProxy() {
    if (!settings) return;
    void run(async () => {
      await api.saveSettings({
        tun: { enabled: false },
      });
      await api.start();
    });
  }

  function onRecoverTun() {
    void run(async () => {
      await api.recoverTun();
    });
  }

  /** In-app elevation (unsigned release): prompt the system authorization
   * dialog to install the privileged helper, then retry the TUN enable. */
  function onInstallHelper() {
    void run(async () => {
      await api.installHelper();
      await api.start();
    });
  }

  /** Windows (plan B): create the scheduled task (one UAC), then retry start. */
  function onEnsureTunElevation() {
    void run(async () => {
      await api.ensureTunElevation();
      await api.start();
    });
  }

  const inboundLabel =
    core?.inbound_host && core.inbound_port
      ? `${core.inbound_host}:${core.inbound_port}`
      : t("common.dash");
  const cliProxyEndpoint = resolveShellProxyEndpoint(settings, {
    host: core?.inbound_host ?? null,
    port: core?.inbound_port ?? null,
  });
  const emptyTitle = running
    ? t("home.empty.runningTitle")
    : t("home.empty.idleTitle");
  const emptyDescription = running
    ? t("home.empty.runningDesc")
    : t("home.empty.idleDesc");
  // Memory is core + app main-process memory — the physical footprint on
  // macOS, the private working set on Windows.
  const memory = status?.memory;
  const powerOn = phone ? vpnActive : proxyOn;
  const canToggle = phone ? !busy : canToggleProxy;
  const effectiveConfiguredTun = (tunOverride ?? configuredTun) && !tunUiHidden;
  // The accessible name and tooltip name the exact capture backend (system
  // proxy vs TUN, docs/tun.md); the visible desktop button stays concise
  // while the card header badge shows the active or configured backend.
  const powerTitle = phone
    ? vpnActive
      ? t("home.power.vpnStop")
      : t("home.power.vpnStart")
    : proxyOn
      ? tunActive
        ? t("home.power.stopTun")
        : t("home.power.stopSystem")
      : effectiveConfiguredTun
        ? t("home.power.startTun")
        : t("home.power.startSystem");
  // The port wait blocks the click. A live TUN ↔ system-proxy flip says
  // "switching"; a cold start of the proxy service says "starting".
  const captureSwitching = settingsSaving && tunOverride !== null && proxyOn;
  const powerLabel = captureSwitching
    ? t("home.power.switching")
    : pending && !proxyOn
      ? t("home.power.starting")
      : proxyOn
        ? t("home.power.stop")
        : t("home.power.start");
  const activeBackendTun = proxyOn ? tunActive : effectiveConfiguredTun;
  const proxyBackendLabel = activeBackendTun
    ? t("home.backend.tun")
    : t("home.backend.system");
  const badgeTone = exitHealth ?? (proxyOn ? "ok" : "off");
  const badgeStyle = EXIT_BADGE[badgeTone];
  // One wiring for the phone's round button and the desktop's labelled one.
  const powerButtonProps = {
    type: "button",
    variant: powerOn ? "default" : "outline",
    disabled: !canToggle,
    "aria-pressed": powerOn,
    "aria-label": powerTitle,
    onClick: onToggleProxy,
    "data-testid": "home-power-button",
  } as const;
  const tunUnavailableText =
    formatUiMessage(status?.tun_unavailable_reason) || t("home.tunUnavailable");
  const permissionRequired = status?.tun_status === "permission_required";
  const recoveryRequired = status?.tun_status === "recovery_required";

  function onHomeScan(parsed: ScannedSubscription) {
    setHomeScannerOpen(false);
    onSubscriptionScan?.(parsed);
    onNavigate?.("subs");
  }

  return (
    <div
      ref={homePanelRef}
      className={cn(
        "home-panel flex min-h-0 flex-1 flex-col gap-3",
        // The phone Home screen scrolls like the Android app, but a visible
        // desktop scrollbar does not belong inside the phone frame.
        phone && "no-scrollbar overflow-y-auto overscroll-contain",
      )}
      data-testid="home-panel"
    >
      {phone ? (
        <TitlebarActions>
          <Button
            type="button"
            size="sm"
            variant="outline"
            aria-label={t("subs.importFromQr")}
            title={t("subs.importFromQr")}
            data-icon-only=""
            data-testid="home-scan-button"
            onClick={() => setHomeScannerOpen(true)}
          >
            <ScanLine aria-hidden="true" />
          </Button>
        </TitlebarActions>
      ) : null}
      {phone && status?.vpn_permission === "denied" && (
        <WarnAlert className="shrink-0">{t("home.warn.vpnPermission")}</WarnAlert>
      )}
      {!phone &&
        proxyAvailable &&
        running &&
        proxyRecorded &&
        status?.system_proxy_applied === false && (
          <WarnAlert className="shrink-0">
            {t("home.warn.proxyOutOfSync")}
          </WarnAlert>
        )}
      {!phone && permissionRequired && (
        <WarnAlert className="shrink-0">
          {status?.helper_supported
            ? t("home.warn.permissionRequired")
            : t("home.warn.permissionRequiredNoHelper")}
          <span className="mt-2 flex flex-wrap gap-2">
            {status?.helper_supported && (
              <Button
                type="button"
                size="sm"
                onClick={onInstallHelper}
                disabled={busy || settingsSaving || status?.helper_installed === true}
              >
                {t("home.installHelper")}
              </Button>
            )}
            {status?.helper_supported === false && (
              <Button
                type="button"
                size="sm"
                onClick={onEnsureTunElevation}
                disabled={busy || settingsSaving}
              >
                {t("home.ensureTunElevation")}
              </Button>
            )}
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={onFallbackToSystemProxy}
              disabled={busy || settingsSaving}
            >
              {t("home.fallbackToSystemProxy")}
            </Button>
          </span>
        </WarnAlert>
      )}
      {!phone && recoveryRequired && (
        <ErrorAlert className="shrink-0">
          {t("home.warn.recoveryRequired")}
          <span className="mt-2 flex flex-wrap gap-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={onRecoverTun}
              disabled={busy || settingsSaving}
            >
              {t("home.retryRecovery")}
            </Button>
          </span>
        </ErrorAlert>
      )}
      {error && <ErrorAlert className="shrink-0">{error}</ErrorAlert>}

      <div
        className={cn(
          "grid gap-3",
          phone
            ? "grid-cols-1"
            : "min-h-0 flex-1 grid-cols-3 grid-rows-[auto_minmax(0,1fr)]",
        )}
      >
        {phone ? (
          <Card size="sm" className="w-full min-w-0" data-testid="home-power-card">
            <CardContent className="flex flex-col gap-3">
              <div className="flex items-center gap-3">
                <div className="flex min-w-0 flex-1 flex-col gap-1">
                  <span
                    className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground"
                    data-testid="home-vpn-state"
                  >
                    <span
                      aria-hidden="true"
                      className={cn("size-2 shrink-0 rounded-full", vpnState.dotClassName)}
                    />
                    {t(vpnState.labelKey)}
                  </span>
                  <span
                    dir="auto"
                    className="truncate text-base font-semibold ltr:text-left rtl:text-right"
                    title={currentNodeLabel}
                    data-testid="home-current-node"
                  >
                    {currentNodeLabel}
                  </span>
                </div>
                <Button
                  {...powerButtonProps}
                  size="icon"
                  className={cn(
                    "size-12 shrink-0 rounded-full",
                    vpnConnected && "bg-primary text-primary-foreground hover:bg-primary/90",
                  )}
                  title={powerTitle}
                >
                  <Power className="size-5" />
                  <span className="sr-only">{powerTitle}</span>
                </Button>
              </div>
              {tunCardVisible && (
                <div className="flex min-w-0 items-center gap-3 text-xs">
                  <span className="shrink-0 font-medium text-muted-foreground">
                    {t("home.tunMode")}
                  </span>
                  <span className="min-w-0 truncate text-muted-foreground" title={tunUnavailableText}>
                    {tunUnavailableText}
                  </span>
                </div>
              )}
              <ProxyModePicker
                variant="segmented"
                value={proxyMode}
                disabled={modeBusy || busy || settingsSaving}
                onChange={(mode) => void onSetMode(mode)}
              />
            </CardContent>
          </Card>
        ) : (
        <Card size="sm" className="w-full min-w-0">
          <CardHeader>
            <CardTitle
              className="truncate text-xs font-medium text-muted-foreground"
              title={t("home.proxyStatus")}
            >
              {t("home.proxyStatus")}
            </CardTitle>
            {(proxyAvailable || configuredTun || tunActive) && (
              <CardAction>
                <Badge
                  variant="secondary"
                  className={cn("-my-0.5 h-5 gap-1 px-1.5 text-[11px]", badgeStyle.badge)}
                  title={exitHealth ? t(EXIT_TITLE[exitHealth]) : undefined}
                  data-testid="home-backend-badge"
                  data-exit={exitHealth ?? (proxyOn ? "on" : "off")}
                >
                  <span
                    aria-hidden="true"
                    className={cn("size-1.5 shrink-0 rounded-full", badgeStyle.dot)}
                  />
                  {proxyBackendLabel}
                </Badge>
              </CardAction>
            )}
          </CardHeader>
          <CardContent className="flex flex-1 flex-col">
            {proxyAvailable || configuredTun || tunActive ? (
              <div className="flex w-full flex-1 flex-col justify-between gap-3">
                <Button
                  {...powerButtonProps}
                  size="lg"
                  title={powerTitle}
                  className="h-auto min-h-11 w-full justify-center gap-1.5 px-2.5 py-2 whitespace-normal"
                >
                  <Power />
                  <span className="min-w-0 text-center text-sm/snug font-medium text-balance wrap-break-word [word-break:auto-phrase]">
                    {powerLabel}
                  </span>
                </Button>
                {tunCardVisible && (
                  <div className="flex items-center gap-3 whitespace-nowrap">
                    <span className="text-xs font-medium text-muted-foreground">
                      {t("home.tunMode")}
                    </span>
                    {configuredTun && !tunActive && !tunAvailable && (
                      <span
                        className="min-w-0 truncate text-xs text-muted-foreground"
                        title={tunUnavailableText}
                      >
                        {tunUnavailableText}
                      </span>
                    )}
                    {!phone && (
                      <div className="ms-auto flex shrink-0 items-center">
                        <Switch
                          checked={tunOverride ?? configuredTun}
                          onCheckedChange={(pressed) => {
                            const s = settings;
                            if (pressed) {
                              if (!s) return;
                              if (
                                status?.helper_supported === true &&
                                (status?.helper_installed !== true ||
                                  status?.helper_stale === true)
                              ) {
                                // No authorized helper, or the installed helper
                                // still runs the previous core (macOS): guide
                                // the user through install/update first; the
                                // TUN-on desire is applied only after it
                                // succeeds (cancel leaves TUN off).
                                tunInstallStartServiceRef.current = false;
                                tunInstall.setOpen(true);
                                return;
                              }
                              if (status?.helper_supported === false) {
                                // Windows (plan B): a one-time elevation component (a
                                // scheduled task) makes TUN work without any further
                                // prompt. The first enable triggers a single UAC to
                                // install it, then the save path applies the live
                                // switch (or records the next-start desire when off).
                                if (settingsSaveRef.current) return;
                                setTunOverride(true);
                                void persistSettings(async () => {
                                  if (status?.tun_elevation_ready !== true) {
                                    await api.ensureTunElevation();
                                  }
                                  await applyTunDesire(true);
                                });
                                return;
                              }
                              onToggleTunSetting(true);
                            } else {
                              onToggleTunSetting(false);
                            }
                          }}
                          disabled={
                            busy ||
                            settingsSaving ||
                            !settings ||
                            status?.tun_available === false
                          }
                          size="lg"
                          aria-label={t("home.tunMode")}
                        />
                      </div>
                    )}
                  </div>
                )}
                {!phone && (
                  <div className="flex items-center gap-3">
                    <span
                      className="min-w-0 flex-1 truncate text-xs font-medium text-muted-foreground"
                      title={t("settings.allowLanHint")}
                    >
                      {t("home.allowLan")}
                    </span>
                    <div className="flex shrink-0 items-center">
                      <Switch
                        checked={lanOverride ?? settings?.allow_lan === true}
                        onCheckedChange={(pressed) => onToggleAllowLan(pressed)}
                        disabled={busy || settingsSaving || !settings}
                        size="lg"
                        aria-label={t("home.allowLan")}
                        data-testid="home-allow-lan"
                      />
                    </div>
                  </div>
                )}
              </div>
            ) : (
              <p className="muted text-sm">
                {t("home.unsupported")}
              </p>
            )}
          </CardContent>
        </Card>
        )}

        {!phone && (
        <Card size="sm" className="w-full min-w-0">
          <CardHeader className="[container-type:normal]">
            <CardTitle
              className="truncate text-xs font-medium text-muted-foreground"
              title={t("home.modeAria")}
            >
              {t("home.modeAria")}
            </CardTitle>
          </CardHeader>
          <CardContent className="flex flex-1 flex-col">
            <ProxyModePicker
              variant="list"
              value={proxyMode}
              disabled={modeBusy || busy || settingsSaving}
              onChange={(mode) => void onSetMode(mode)}
            />
          </CardContent>
        </Card>
        )}

        {!phone && <MemoryCard memory={memory} coreRunning={running} />}

        {!phone && (
          <div className="col-start-1 row-start-2 flex min-h-0 min-w-0 flex-col gap-3 overflow-y-auto">
            <Card
              size="sm"
              className="flex w-full min-h-fit min-w-0 flex-1 flex-col"
            >
              <CardHeader>
                <CardTitle className="text-xs font-medium text-muted-foreground">
                  {t("home.outboundTitle")}
                </CardTitle>
                <CardAction>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-xs"
                    className="-my-1.5 -me-1.5 text-muted-foreground"
                    aria-label={t("home.landingMap.expand")}
                    title={t("home.landingMap.expand")}
                    data-testid="home-landing-expand"
                    onClick={() => setLandingMapOpen(true)}
                  >
                    <Maximize2 />
                  </Button>
                </CardAction>
              </CardHeader>
              <CardContent className="flex min-h-0 flex-1 flex-col gap-2">
                {/* The globe scales with the card: it takes the height the
                    card has left (at least 64px), so the column never
                    overflows into a scrollbar. */}
                <LandingMap
                  country={landingCountry}
                  state={landingMapState}
                  expanded={landingMapOpen}
                  className="h-auto min-h-16 flex-1"
                />
                <ItemGroup className="w-full shrink-0 gap-0">
                  {outboundRows.map((row, index) => (
                    <div key={row.label} className="flex flex-1 flex-col">
                      {index > 0 ? <ItemSeparator className="my-0" /> : null}
                      <Item size="xs" className="flex-1 justify-between rounded-none px-0 pb-0">
                        <ItemDescription className="whitespace-nowrap">{row.label}</ItemDescription>
                        <ItemTitle
                          className={cn("min-w-0 flex-1 justify-end", row.valueClassName)}
                          title={row.value}
                          data-testid={row.testId}
                          data-selectable=""
                        >
                          <span dir="auto" className="min-w-0 truncate">
                            {row.value}
                          </span>
                        </ItemTitle>
                      </Item>
                    </div>
                  ))}
                </ItemGroup>
              </CardContent>
            </Card>
            <LandingMapDialog
              open={landingMapOpen}
              onOpenChange={setLandingMapOpen}
              country={landingCountry}
              ip={landingIp}
              originCountry={originCountry}
              originIp={originIp}
            />

            {/* Inbound keeps its content height; the landing probe card above
                takes the rest of the column, so the globe gets the space. */}
            <Card size="sm" className="flex w-full min-h-fit min-w-0 shrink-0 flex-col">
              <CardHeader>
                <CardTitle className="text-xs font-medium text-muted-foreground">
                  {t("home.inboundTitle")}
                </CardTitle>
              </CardHeader>
              <CardContent className="flex flex-col gap-3">
                <p
                  className="text-center font-mono text-sm tabular-nums"
                  data-testid="home-inbound-address"
                  data-selectable=""
                >
                  {inboundLabel}
                </p>
                {cliProxyEndpoint ? (
                  <div className="flex flex-col gap-2">
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="w-full justify-center gap-2"
                      aria-label={t("home.copyCliProxy")}
                      title={t("home.copyCliProxyHint")}
                      onClick={() => void onCopyCliProxy()}
                    >
                      <Copy />
                      <span className="truncate text-xs">
                        {copiedCliProxy
                          ? t("home.copyCliProxyCopied")
                          : t("home.copyCliProxy")}
                      </span>
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="w-full justify-center gap-2"
                      aria-label={t("home.openCliProxy")}
                      title={t("home.openCliProxyHint")}
                      onClick={() => void onOpenCliProxy()}
                    >
                      <Terminal />
                      <span className="truncate text-xs">{t("home.openCliProxy")}</span>
                    </Button>
                  </div>
                ) : null}
              </CardContent>
            </Card>
          </div>
        )}

        {!phone && (
          <div className="col-span-2 col-start-2 row-start-2 flex min-h-0 min-w-0 flex-col gap-3">
            {/* The connection list takes three fifths of this column; the chart keeps two fifths. */}
            <ConnectionStatsCard
              className="min-h-0 flex-[3_1_0%]"
              running={running}
              active={active}
              paused={modeBusy || busy}
              onOpen={onNavigate ? () => onNavigate("connections") : undefined}
            />
            <Card
              size="sm"
              className="flex min-h-0 w-full min-w-0 flex-[2_1_0%] flex-col"
            >
              <CardHeader className="shrink-0">
                <CardTitle className="text-xs font-medium text-muted-foreground">
                  {t("home.trafficTitle")}
                </CardTitle>
              </CardHeader>
              <CardContent className="flex min-h-0 flex-1 flex-col">
                {!hasNodes && !running ? (
                  <EmptyState
                    framed={false}
                    className="my-auto"
                    title={emptyTitle}
                    description={emptyDescription}
                    actionLabel={t("home.goToSubs")}
                    onAction={() => onNavigate?.("subs")}
                  />
                ) : (
                  <>
                    {!hasNodes ? (
                      <div className="mb-3 flex shrink-0 flex-wrap items-center justify-between gap-3">
                        <div className="min-w-0">
                          <p className="text-sm font-medium">{emptyTitle}</p>
                          <p className="text-xs text-muted-foreground">
                            {t("home.autoSwitchHint")}
                          </p>
                        </div>
                        <Button
                          type="button"
                          size="sm"
                          onClick={() => onNavigate?.("subs")}
                        >
                          {t("home.goToSubs")}
                        </Button>
                      </div>
                    ) : null}
                    <TrafficChart
                      className="min-h-0"
                      running={running}
                      paused={modeBusy || busy || !active}
                    />
                  </>
                )}
              </CardContent>
            </Card>
          </div>
        )}

      </div>

      {phone ? (
        <div className="flex flex-[1_0_auto] flex-col">
          <Nodes
            onNavigate={onNavigate}
            active={active}
            embedded
            scrollContainerRef={homePanelRef}
          />
        </div>
      ) : null}

      {!tunUiHidden && (
        <TunInstallDialog
          open={tunInstall.open}
          onOpenChange={tunInstall.setOpen}
          onConfirm={tunInstall.confirm}
          busy={settingsSaving}
          stale={status?.helper_stale === true}
        />
      )}
      {phone && homeScannerOpen ? (
        <SubscriptionQrScreen
          demoAlbumScan={demoAlbumScan}
          onClose={() => setHomeScannerOpen(false)}
          onResult={onHomeScan}
        />
      ) : null}
    </div>
  );
}
