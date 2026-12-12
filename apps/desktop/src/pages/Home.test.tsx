// SPDX-License-Identifier: GPL-3.0-or-later

import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { t, isMessageKey } from "../lib/i18n";
import { clearNodesSnapshot, readNodesSnapshot, writeNodesSnapshot } from "../lib/nodes";
import { Home } from "./Home";
import { PaneVisibleContext } from "../lib/paneVisibility";
import {
  installTitlebarActionsSlot,
  removeTitlebarActionsSlot,
} from "../test/titlebar";
import { RUNTIME_STATUS_FALLBACK_MS } from "../lib/runtimeStore";

const phoneShell = vi.hoisted(() => ({ value: false }));

vi.mock("@platform/shell", () => ({
  isPhoneShell: () => phoneShell.value,
}));

const getStatus = vi.fn();
const getMcpStatus = vi.fn();
const listNodes = vi.fn();
const getSettings = vi.fn();
const getTrafficSnapshot = vi.fn();
const getConnectionStats = vi.fn();
const setProxyMode = vi.fn();
const start = vi.fn();
const stop = vi.fn();
const stopSystemProxy = vi.fn();
const saveSettings = vi.fn();
const recoverTun = vi.fn();
const installHelper = vi.fn();
const relaunchElevatedForTun = vi.fn();
const ensureTunElevation = vi.fn();
const copyProxyCommand = vi.fn();
const openProxyTerminal = vi.fn();
const listenStateChanged = vi.fn();

/** Handler the page registers for `app://state-changed` (tray actions). */
let stateChangedHandler: (() => void) | null = null;

/** The desktop Home memory card. */
/** The phone Home still shows the selected node. Desktop proxy status shows
 * Allow LAN instead. */
function currentNodeRow(container: HTMLElement): HTMLElement {
  return within(container).getByTestId("home-current-node");
}

function memoryCard(container: HTMLElement): HTMLElement {
  const card = within(container).getByText(t("home.memoryTitle")).closest("[data-slot=card]");
  if (!card) throw new Error("home memory card not found");
  return card as HTMLElement;
}

vi.mock("../api/client", () => ({
  api: {
    getStatus: (...args: unknown[]) => getStatus(...args),
    getMcpStatus: (...args: unknown[]) => getMcpStatus(...args),
    listNodes: (...args: unknown[]) => listNodes(...args),
    getSettings: (...args: unknown[]) => getSettings(...args),
    getTrafficSnapshot: (...args: unknown[]) => getTrafficSnapshot(...args),
    getTrafficSince: (...args: unknown[]) => getTrafficSnapshot(...args),
    getConnectionStats: (...args: unknown[]) => getConnectionStats(...args),
    setProxyMode: (...args: unknown[]) => setProxyMode(...args),
    start: (...args: unknown[]) => start(...args),
    stop: (...args: unknown[]) => stop(...args),
    stopSystemProxy: (...args: unknown[]) => stopSystemProxy(...args),
    saveSettings: (...args: unknown[]) => saveSettings(...args),
    recoverTun: (...args: unknown[]) => recoverTun(...args),
    installHelper: (...args: unknown[]) => installHelper(...args),
    relaunchElevatedForTun: (...args: unknown[]) =>
      relaunchElevatedForTun(...args),
    ensureTunElevation: (...args: unknown[]) => ensureTunElevation(...args),
    copyProxyCommand: (...args: unknown[]) => copyProxyCommand(...args),
    openProxyTerminal: (...args: unknown[]) => openProxyTerminal(...args),
    listenStateChanged: (...args: unknown[]) => listenStateChanged(...args),
  },
  formatInvokeError: (err: unknown) => String(err),
  formatUiMessage: (msg: unknown) => {
    if (!msg) return "";
    if (typeof msg === "string") return msg;
    const m = msg as { key?: string; params?: Record<string, string> };
    if (!m.key) return String(msg);
    if (m.key === "ui.raw") return m.params?.text ?? "";
    return isMessageKey(m.key) ? t(m.key, m.params) : m.key;
  },
}));

const tunStatus = {
  traffic_capture: "inactive",
  configured_tun: false,
  tun_status: "disabled",
  tun_interface: null,
  tun_error: null,
  capture_transition_id: null,
  tun_available: true,
  tun_unavailable_reason: null,
  tun_ui_hidden: false,
  tun_ipv6_disabled: false,
  helper_installed: false,
  helper_supported: true,
  launch_at_login_supported: true,
  helper_stale: false,
  tun_elevation_ready: true,
  // App-only figure by default: the core is stopped in most fixtures.
  memory: {
    app_bytes: 38 * 1024 * 1024,
    core_bytes: null,
    total_bytes: 38 * 1024 * 1024,
    bands: { warn_mb: 60, bad_mb: 100 },
  },
} as const;

const tunSettings = {
  enabled: false,
  interface_name: null,
  ipv4_address: "172.19.0.1/30",
  ipv6_address: "fdfe:dcba:9876::1/126",
  mtu: 9000,
  auto_route: true,
  strict_route: true,
  stack: "gvisor",
  dns_hijack: false,
} as const;

describe("Home", () => {
  beforeEach(() => {
    phoneShell.value = false;
    vi.clearAllMocks();
    stateChangedHandler = null;
    listenStateChanged.mockImplementation((handler: () => void) => {
      stateChangedHandler = handler;
      return Promise.resolve(() => {});
    });
    clearNodesSnapshot();
    getStatus.mockResolvedValue({
      core: {
        status: "stopped",
        message: null,
        inbound_host: null,
        inbound_port: null,
      },
      subscription_count: 0,
      proxy_recovery_warning: null,
      system_proxy_applied: null,
      system_proxy_recorded: null,
      system_proxy_available: true,
      ...tunStatus,
    });
    getMcpStatus.mockResolvedValue({
      supported: true,
      enabled: true,
      running: true,
      endpoint: "127.0.0.1:4567",
      client_count: 0,
      tool_count: 34,
      bridge_executable: "/Applications/ice-box.app/Contents/MacOS/ice-box",
      bridge_args: ["--mcp-stdio", "--data-dir", "/tmp/ice-box"],
      client_config: "{}",
      error: null,
    });
    listNodes.mockResolvedValue([]);
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });
    getTrafficSnapshot.mockResolvedValue({ points: [], latest: null, peak: null });
    getConnectionStats.mockResolvedValue({
      running: true,
      count: 0,
      upload_total: 0,
      download_total: 0,
      connections: [],
    });
    start.mockResolvedValue(undefined);
    stop.mockResolvedValue(undefined);
    stopSystemProxy.mockResolvedValue(undefined);
    saveSettings.mockResolvedValue(undefined);
    recoverTun.mockResolvedValue(null);
  });

  it("shows the memory card on the desktop Home", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      has_nodes: true,
      selected_outbound: {
        tag: "Proxies",
        outbound_type: "selector",
        group_now: "HK-1",
        landing_ip: "1.36.1.1",
        landing_country: "HK",
      },
      ...tunStatus,
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: "Proxies",
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(memoryCard(container)).toBeInTheDocument();
    });
    expect(view.queryByTestId("home-health-core")).toBeNull();
    expect(view.getByText(t("home.trafficTitle"))).toBeInTheDocument();
    expect(view.getByText(t("home.proxyStatus"))).toBeInTheDocument();
    expect(view.getByText(t("home.memoryTitle"))).toBeInTheDocument();
    expect(memoryCard(container)).toBeInTheDocument();
    const inboundCard = view
      .getByText(t("home.inboundTitle"))
      .closest("[data-slot=card]") as HTMLElement;
    expect(within(inboundCard).getByTestId("home-inbound-address")).toHaveTextContent(
      "127.0.0.1:17890",
    );
    expect(
      within(inboundCard).getByRole("button", { name: t("home.copyCliProxy") }),
    ).toBeInTheDocument();
    expect(
      within(inboundCard).getByRole("button", { name: t("home.openCliProxy") }),
    ).toBeInTheDocument();
    const outboundCard = view
      .getByText(t("home.outboundTitle"))
      .closest("[data-slot=card]") as HTMLElement;
    // Landing probe: globe and exit IP; the node lives in the proxy card.
    expect(within(outboundCard).queryByText("Proxies → HK-1")).toBeNull();
    expect(within(outboundCard).getByTestId("home-outbound-ip")).toHaveTextContent(
      "🇭🇰 1.36.1.1",
    );
    expect(within(outboundCard).queryByTestId("home-landing-region")).toBeNull();
    expect(view.getByTestId("home-panel")).toBeInTheDocument();
    // Outbound mode is its own module, beside the proxy status card.
    const statusCard = view
      .getByText(t("home.proxyStatus"))
      .closest("[data-slot=card]") as HTMLElement;
    expect(
      within(statusCard).queryByRole("radiogroup", { name: t("home.modeAria") }),
    ).toBeNull();
    expect(view.getByRole("radiogroup", { name: t("home.modeAria") })).toHaveAttribute(
      "data-orientation",
      "vertical",
    );
    expect(view.getByRole("radio", { name: t("home.mode.rule") })).toHaveAttribute("data-state", "on");
    expect(view.getByRole("radio", { name: t("home.mode.global") })).toHaveAttribute("data-state", "off");
    expect(view.getByRole("radio", { name: t("home.mode.direct") })).toHaveAttribute("data-state", "off");
    expect(
      within(statusCard).getByRole("button", { name: t("home.power.stopSystem") }),
    ).toBeInTheDocument();
    // TUN mode lives inside the proxy status card, under the power button.
    expect(
      within(statusCard).getByRole("switch", { name: t("home.tunMode") }),
    ).toBeInTheDocument();
    expect(within(statusCard).getByText(t("home.tunMode"))).toBeInTheDocument();
    expect(view.queryByRole("button", { name: t("nodes.batchTest") })).toBeNull();
  });

  function statusWithMemory(memory: {
    app_bytes: number | null;
    core_bytes: number | null;
    total_bytes: number;
    bands?: { warn_mb: number; bad_mb: number };
  }, coreStatus: "running" | "stopped" = "running") {
    return {
      core: {
        status: coreStatus,
        message: null,
        inbound_host: coreStatus === "running" ? "127.0.0.1" : null,
        inbound_port: coreStatus === "running" ? 17890 : null,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
      // Baseline bands unless the case sends its own, as a backend would.
      memory: { bands: { warn_mb: 60, bad_mb: 100 }, ...memory },
    };
  }

  it("pauses status polling while its pane is hidden", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      getStatus.mockResolvedValue({
        core: {
          status: "running",
          message: null,
          inbound_host: "127.0.0.1",
          inbound_port: 17890,
        },
        subscription_count: 1,
        proxy_recovery_warning: null,
        system_proxy_applied: true,
        system_proxy_recorded: true,
        system_proxy_available: true,
        has_nodes: true,
        ...tunStatus,
      });
      getSettings.mockResolvedValue({
        mixed_listen: "127.0.0.1",
        mixed_port: 17890,
        clash_api_listen: "127.0.0.1",
        clash_api_port: 19090,
        selected_tag: null,
        auto_set_system_proxy: true,
        proxy_service_enabled: false,
        allow_lan: false,
        proxy_mode: "rule",
      });

      const tree = (visible: boolean) => (
        <PaneVisibleContext value={visible}>
          <Home active={visible} />
        </PaneVisibleContext>
      );
      const rendered = render(tree(true));
      await waitFor(() => {
        expect(getStatus).toHaveBeenCalled();
      });

      rendered.rerender(tree(false));
      const reads = getStatus.mock.calls.length;
      await act(async () => {
        await vi.advanceTimersByTimeAsync(RUNTIME_STATUS_FALLBACK_MS * 2 + 3000);
      });
      expect(getStatus.mock.calls.length).toBe(reads);

      rendered.rerender(tree(true));
      await waitFor(() => {
        expect(getStatus.mock.calls.length).toBeGreaterThan(reads);
      });
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows the core + app memory figure with the breakdown tooltip", async () => {
    getStatus.mockResolvedValue(
      statusWithMemory({
        app_bytes: 38 * 1024 * 1024,
        core_bytes: 14 * 1024 * 1024,
        total_bytes: 52 * 1024 * 1024,
      }),
    );

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByTestId("home-health-memory")).toHaveTextContent("52 MB");
    });
    const row = view.getByTestId("home-health-memory");
    expect(row.className).toContain("text-xl");
    expect(row.className).toContain("text-ok");
    expect(row).toHaveAttribute(
      "title",
      t("home.memory.tooltip", { core: "14 MB", app: "38 MB" }),
    );
  });

  it("splits the memory bar and legend into core and app", async () => {
    getStatus.mockResolvedValue(
      statusWithMemory({
        app_bytes: 38 * 1024 * 1024,
        core_bytes: 14 * 1024 * 1024,
        total_bytes: 52 * 1024 * 1024,
      }),
    );

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByTestId("home-memory-core")).toHaveTextContent("14 MB");
    });
    expect(view.getByTestId("home-memory-app")).toHaveTextContent("38 MB");
    // The bar is the 52 MB total: 14 of 52, then the rest. No empty scale.
    expect(view.getByTestId("home-memory-bar-core")).toHaveStyle({ width: "26.92%" });
    expect(view.getByTestId("home-memory-bar-app")).toHaveStyle({ width: "73.08%" });
    expect(view.getByTestId("home-memory-bar")).toHaveAccessibleName(
      t("home.memory.tooltip", { core: "14 MB", app: "38 MB" }),
    );
    expect(view.queryByTestId("home-memory-pie")).toBeNull();
  });

  it("fills the memory bar with the core and app split when usage is high", async () => {
    getStatus.mockResolvedValue(
      statusWithMemory({
        app_bytes: 150 * 1024 * 1024,
        core_bytes: 50 * 1024 * 1024,
        total_bytes: 200 * 1024 * 1024,
      }),
    );

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByTestId("home-health-memory")).toHaveTextContent("200 MB");
    });
    expect(view.getByTestId("home-memory-bar-core")).toHaveStyle({ width: "25%" });
    expect(view.getByTestId("home-memory-bar-app")).toHaveStyle({ width: "75%" });
    expect(view.getByTestId("home-memory-bar-core").className).toContain("bg-destructive");
  });

  it("draws the bar as the split of the total, not a fixed scale", async () => {
    getStatus.mockResolvedValue(
      statusWithMemory({
        app_bytes: 35 * 1024 * 1024,
        core_bytes: 70 * 1024 * 1024,
        total_bytes: 105 * 1024 * 1024,
      }),
    );

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByTestId("home-health-memory")).toHaveTextContent("105 MB");
    });
    // 70 of 105, then the rest. A 150 MB scale would have left the bar partly empty.
    expect(view.getByTestId("home-memory-bar-core")).toHaveStyle({ width: "66.67%" });
    expect(view.getByTestId("home-memory-bar-app")).toHaveStyle({ width: "33.33%" });
  });

  it("draws the bands the backend sends", async () => {
    // The macOS backend reports bands 20 MB above the baseline.
    getStatus.mockResolvedValue(
      statusWithMemory({
        app_bytes: 50 * 1024 * 1024,
        core_bytes: 22 * 1024 * 1024,
        total_bytes: 72 * 1024 * 1024,
        bands: { warn_mb: 80, bad_mb: 120 },
      }),
    );

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByTestId("home-health-memory")).toHaveTextContent("72 MB");
    });
    // 72 MB is yellow against the baseline bands and green against these.
    expect(view.getByTestId("home-memory-bar-core").className).toContain("bg-ok");
    expect(view.getByTestId("home-memory-bar-core")).toHaveStyle({ width: "30.56%" });
    expect(view.getByTestId("home-memory-bar-app")).toHaveStyle({ width: "69.44%" });
  });

  it("colours the full bar from the total even past the red mark", async () => {
    getStatus.mockResolvedValue(
      statusWithMemory({
        app_bytes: 91 * 1024 * 1024,
        core_bytes: 30 * 1024 * 1024,
        total_bytes: 121 * 1024 * 1024,
        bands: { warn_mb: 80, bad_mb: 120 },
      }),
    );

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByTestId("home-health-memory")).toHaveTextContent("121 MB");
    });
    expect(view.getByTestId("home-memory-bar-core")).toHaveStyle({ width: "24.79%" });
    expect(view.getByTestId("home-memory-bar-app")).toHaveStyle({ width: "75.21%" });
    expect(view.getByTestId("home-memory-bar-core").className).toContain("bg-destructive");
  });

  it("keeps the memory breakdown adding up to the figure it labels", async () => {
    getStatus.mockResolvedValue(
      statusWithMemory({
        app_bytes: 30.4 * 1024 * 1024,
        core_bytes: 30.4 * 1024 * 1024,
        total_bytes: 60.8 * 1024 * 1024,
      }),
    );

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByTestId("home-health-memory")).toHaveTextContent("60 MB");
    });
    expect(view.getByTestId("home-health-memory")).toHaveAttribute(
      "title",
      t("home.memory.tooltip", { core: "30 MB", app: "30 MB" }),
    );
  });

  it.each([
    { mb: 59, toneClass: "text-ok" },
    { mb: 60, toneClass: "text-warn" },
    { mb: 99, toneClass: "text-warn" },
    { mb: 100, toneClass: "text-destructive" },
  ])(
    "bands the displayed $mb MB memory value as $toneClass",
    async ({ mb, toneClass }) => {
      getStatus.mockResolvedValue(
        statusWithMemory({
          app_bytes: mb * 1024 * 1024,
          core_bytes: null,
          total_bytes: mb * 1024 * 1024,
        }),
      );

      const { container } = render(<Home />);
      const view = within(container);

      await waitFor(() => {
        expect(view.getByTestId("home-health-memory")).toHaveTextContent(`${mb} MB`);
      });
      expect(view.getByTestId("home-health-memory").className).toContain(toneClass);
    },
  );

  it("falls back to the app-only figure when the core is unreadable", async () => {
    getStatus.mockResolvedValue(
      statusWithMemory({
        app_bytes: 41 * 1024 * 1024,
        core_bytes: null,
        total_bytes: 41 * 1024 * 1024,
      }),
    );

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByTestId("home-health-memory")).toHaveTextContent("41 MB");
    });
    expect(view.getByTestId("home-health-memory")).toHaveAttribute(
      "title",
      t("home.memory.tooltipUnreadable", { app: "41 MB" }),
    );
    expect(view.getByTestId("home-memory-core")).toHaveTextContent(
      t("home.memory.coreUnreadable"),
    );
  });

  it("notes a stopped core instead of an unreadable one", async () => {
    getStatus.mockResolvedValue(
      statusWithMemory(
        {
          app_bytes: 41 * 1024 * 1024,
          core_bytes: null,
          total_bytes: 41 * 1024 * 1024,
        },
        "stopped",
      ),
    );

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByTestId("home-health-memory")).toHaveTextContent("41 MB");
    });
    expect(view.getByTestId("home-health-memory")).toHaveAttribute(
      "title",
      t("home.memory.tooltipAppOnly", { app: "41 MB" }),
    );
    expect(view.getByTestId("home-memory-core")).toHaveTextContent(
      t("home.memory.coreStopped"),
    );
  });

  it("shows a dash when no process memory could be read", async () => {
    getStatus.mockResolvedValue(
      statusWithMemory({ app_bytes: null, core_bytes: null, total_bytes: 0 }),
    );

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByTestId("home-health-memory")).toHaveTextContent(t("common.dash"));
    });
    const row = view.getByTestId("home-health-memory");
    expect(row.className).not.toContain("text-ok");
    expect(row.className).not.toContain("text-warn");
    expect(row.className).not.toContain("text-destructive");
  });

  it("shows Allow LAN in the proxy status card instead of the current node", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      has_nodes: true,
      selected_outbound: {
        tag: "Proxies",
        outbound_type: "selector",
        group_now: "HK-1",
        landing_ip: "1.36.1.1",
        landing_country: "HK",
      },
      ...tunStatus,
    });
    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByTestId("home-allow-lan")).toBeInTheDocument();
    });
    expect(view.getByRole("switch", { name: t("home.allowLan") })).toHaveAttribute(
      "aria-checked",
      "false",
    );
    expect(view.queryByTestId("home-proxy-current-node")).toBeNull();
    expect(view.queryByTestId("home-health-mcp")).toBeNull();
    expect(getMcpStatus).not.toHaveBeenCalled();
  });

  it("saves Allow LAN from the proxy status switch", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: true,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });

    let allowLan = false;
    getSettings.mockImplementation(async () => ({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: true,
      allow_lan: allowLan,
      proxy_mode: "rule" as const,
      tun: tunSettings,
    }));
    saveSettings.mockImplementation(async (patch: { allow_lan?: boolean }) => {
      if (typeof patch.allow_lan === "boolean") allowLan = patch.allow_lan;
    });

    const { container } = render(<Home />);
    const view = within(container);
    const toggle = await view.findByRole("switch", { name: t("home.allowLan") });
    expect(toggle).toHaveAttribute("aria-checked", "false");

    const readsBefore = getSettings.mock.calls.length;
    fireEvent.click(toggle);
    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith({ allow_lan: true });
      expect(getSettings.mock.calls.length).toBeGreaterThan(readsBefore);
    });
    expect(toggle).toHaveAttribute("aria-checked", "true");
  });

  it("rolls Allow LAN back when the save fails", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: true,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });
    saveSettings.mockRejectedValue("lan failed");

    const { container } = render(<Home />);
    const view = within(container);
    const toggle = await view.findByRole("switch", { name: t("home.allowLan") });

    fireEvent.click(toggle);
    await waitFor(() => {
      expect(view.getByRole("alert")).toHaveTextContent("lan failed");
      expect(toggle).toHaveAttribute("aria-checked", "false");
    });
  });

  it("holds polls and other controls while Allow LAN is saving", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      getStatus.mockResolvedValue({
        core: {
          status: "running",
          message: null,
          inbound_host: "127.0.0.1",
          inbound_port: 17890,
        },
        subscription_count: 1,
        proxy_recovery_warning: null,
        system_proxy_applied: true,
        system_proxy_recorded: true,
        system_proxy_available: true,
        ...tunStatus,
      });
      getSettings.mockResolvedValue({
        mixed_listen: "127.0.0.1",
        mixed_port: 17890,
        clash_api_listen: "127.0.0.1",
        clash_api_port: 19090,
        selected_tag: null,
        auto_set_system_proxy: true,
        proxy_service_enabled: true,
        allow_lan: false,
        proxy_mode: "rule",
        tun: tunSettings,
      });
      let release: () => void = () => {};
      saveSettings.mockImplementation(
        () =>
          new Promise<void>((resolve) => {
            release = resolve;
          }),
      );

      const { container } = render(<Home />);
      const view = within(container);
      const toggle = await view.findByRole("switch", { name: t("home.allowLan") });
      const settingsReads = getSettings.mock.calls.length;
      const statusReads = getStatus.mock.calls.length;

      fireEvent.click(toggle);
      await waitFor(() => {
        expect(toggle).toHaveAttribute("aria-checked", "true");
        expect(view.getByTestId("home-power-button")).toBeDisabled();
        expect(view.getByRole("radio", { name: t("home.mode.global") })).toBeDisabled();
        expect(view.getByRole("switch", { name: t("home.tunMode") })).toBeDisabled();
      });

      expect(stateChangedHandler).toEqual(expect.any(Function));
      stateChangedHandler?.();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(RUNTIME_STATUS_FALLBACK_MS);
      });
      expect(getSettings.mock.calls.length).toBe(settingsReads);
      expect(getStatus.mock.calls.length).toBe(statusReads);

      fireEvent.click(view.getByRole("radio", { name: t("home.mode.global") }));
      fireEvent.click(view.getByTestId("home-power-button"));
      expect(setProxyMode).not.toHaveBeenCalled();
      expect(stopSystemProxy).not.toHaveBeenCalled();

      release();
      await waitFor(() => {
        expect(view.getByTestId("home-power-button")).toBeEnabled();
      });
    } finally {
      vi.useRealTimers();
    }
  });

  it("leaves core status to the logo in the phone shell", async () => {
    phoneShell.value = true;
    const { container } = render(<Home />);
    const view = within(container);

    expect(view.getByRole("radiogroup", { name: t("home.modeAria") })).toHaveAttribute(
      "data-orientation",
      "horizontal",
    );

    await waitFor(() => {
      expect(view.getByTestId("home-current-node")).toBeInTheDocument();
    });
    expect(view.queryByTestId("home-proxy-core-status")).toBeNull();
    expect(view.queryByText(t("home.memoryTitle"))).toBeNull();
    expect(view.queryByTestId("home-health-core")).toBeNull();
    expect(view.queryByTestId("home-health-memory")).toBeNull();
    expect(view.queryByTestId("home-health-mcp")).toBeNull();
    expect(getMcpStatus).not.toHaveBeenCalled();
  });

  it("opens the scanner from the phone home header", () => {
    phoneShell.value = true;
    installTitlebarActionsSlot();
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: { getUserMedia: vi.fn(() => new Promise(() => {})) },
    });
    try {
      render(<Home />);
      fireEvent.click(screen.getByTestId("home-scan-button"));
      expect(screen.getByRole("dialog", { name: t("subs.importQrTitle") })).toBeInTheDocument();
      expect(screen.queryByRole("dialog", { name: t("subs.importTitle") })).not.toBeInTheDocument();
    } finally {
      removeTitlebarActionsSlot();
    }
  });

  it("hands a home scan to the subscriptions page", async () => {
    phoneShell.value = true;
    installTitlebarActionsSlot();
    const onSubscriptionScan = vi.fn();
    const onNavigate = vi.fn();
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: {
        getUserMedia: vi.fn().mockResolvedValue({
          getTracks: () => [{ stop: vi.fn() }],
        }),
      },
    });
    vi.stubGlobal(
      "BarcodeDetector",
      class {
        async detect() {
          return [
            {
              rawValue:
                "clash://install-config?url=https%3A%2F%2Fexample.com%2Ffrom-qr&name=Home",
            },
          ];
        }
      },
    );
    const readyState = Object.getOwnPropertyDescriptor(
      HTMLMediaElement.prototype,
      "readyState",
    );
    Object.defineProperty(HTMLMediaElement.prototype, "readyState", {
      configurable: true,
      get: () => HTMLMediaElement.HAVE_CURRENT_DATA,
    });
    const play = vi.spyOn(HTMLMediaElement.prototype, "play").mockResolvedValue(undefined);
    try {
      render(<Home onSubscriptionScan={onSubscriptionScan} onNavigate={onNavigate} />);
      fireEvent.click(screen.getByTestId("home-scan-button"));
      await waitFor(() => {
        expect(onSubscriptionScan).toHaveBeenCalledWith({
          kind: "url",
          url: "https://example.com/from-qr",
          name: "Home",
        });
      });
      expect(onNavigate).toHaveBeenCalledWith("subs");
      expect(screen.queryByRole("dialog", { name: t("subs.importTitle") })).not.toBeInTheDocument();
    } finally {
      play.mockRestore();
      vi.unstubAllGlobals();
      if (readyState) {
        Object.defineProperty(HTMLMediaElement.prototype, "readyState", readyState);
      }
      removeTitlebarActionsSlot();
    }
  });

  it("re-reads status and settings after an out-of-window state change", async () => {
    // Sitting on Home with the service off and mode Rule.
    const { container } = render(<Home />);
    const view = within(container);
    await waitFor(() => {
      expect(
        view.getByRole("button", { name: t("home.power.startSystem") }),
      ).toBeInTheDocument();
    });
    expect(
      view.getByRole("radio", { name: t("home.mode.rule") }),
    ).toHaveAttribute("data-state", "on");

    // The tray menu starts the service and switches the mode.
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 0,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: true,
      allow_lan: false,
      proxy_mode: "global",
      tun: tunSettings,
    });

    await act(async () => {
      stateChangedHandler?.();
    });

    await waitFor(() => {
      expect(
        view.getByRole("button", { name: t("home.power.stopSystem") }),
      ).toBeInTheDocument();
    });
    expect(
      view.getByRole("radio", { name: t("home.mode.global") }),
    ).toHaveAttribute("data-state", "on");
    expect(
      view.getByRole("radio", { name: t("home.mode.rule") }),
    ).toHaveAttribute("data-state", "off");
  });

  it("ignores a poll response that finishes after the pane is deactivated", async () => {
    let resolveStatus: (value: unknown) => void = () => {};
    getStatus.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveStatus = resolve;
        }),
    );
    const { container, rerender } = render(<Home active />);
    const view = within(container);

    await waitFor(() => {
      expect(getStatus).toHaveBeenCalled();
    });
    rerender(<Home active={false} />);

    await act(async () => {
      resolveStatus({
        core: {
          status: "running",
          message: null,
          inbound_host: "127.0.0.1",
          inbound_port: 17890,
        },
        subscription_count: 1,
        proxy_recovery_warning: null,
        system_proxy_applied: true,
        system_proxy_recorded: true,
        system_proxy_available: true,
        has_nodes: true,
        selected_outbound: {
          tag: "stale-node",
          outbound_type: "trojan",
          group_now: null,
        },
        ...tunStatus,
      });
      await Promise.resolve();
    });

    expect(view.queryByText(/stale-node/)).toBeNull();
    expect(readNodesSnapshot()).toBeUndefined();
  });

  it("does not refetch settings on the fallback status poll", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      render(<Home />);
      await waitFor(() => {
        expect(getSettings).toHaveBeenCalled();
      });
      const settingsCalls = getSettings.mock.calls.length;
      const statusCalls = getStatus.mock.calls.length;

      await act(async () => {
        await vi.advanceTimersByTimeAsync(10000);
      });

      expect(getSettings.mock.calls.length).toBe(settingsCalls);
      expect(getStatus.mock.calls.length).toBeGreaterThan(statusCalls);
      expect(listNodes).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it("updates outbound when the shared node snapshot changes", async () => {
    phoneShell.value = true;
    getStatus.mockResolvedValue({
      core: { status: "stopped", message: null, inbound_host: null, inbound_port: null },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: null,
      system_proxy_recorded: null,
      system_proxy_available: true,
      has_nodes: true,
      selected_outbound: { tag: "node-a", outbound_type: "socks", group_now: null },
      ...tunStatus,
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: "node-a",
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });

    const { container } = render(<Home />);
    await waitFor(() => {
      expect(
        within(currentNodeRow(container)).getByText(t("home.outboundTyped", { tag: "node-a", type: "socks" })),
      ).toBeInTheDocument();
    });

    writeNodesSnapshot({
      nodes: [
        { tag: "node-a", outbound_type: "socks", group_now: null, group_all: null },
        { tag: "node-b", outbound_type: "vmess", group_now: null, group_all: null },
      ],
      selectedTag: "node-b",
      running: false,
    });

    await waitFor(() => {
      expect(
        within(currentNodeRow(container)).getByText(t("home.outboundTyped", { tag: "node-b", type: "vmess" })),
      ).toBeInTheDocument();
    });
  });

  it("keeps a node switch that lands while Home is refetching settings", async () => {
    phoneShell.value = true;
    const nodeList = [
      { tag: "node-a", outbound_type: "socks", group_now: null, group_all: null },
      { tag: "node-b", outbound_type: "vmess", group_now: null, group_all: null },
    ];
    const settingsFor = (tag: string) => ({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: tag,
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });
    getStatus.mockResolvedValue({
      core: { status: "stopped", message: null, inbound_host: null, inbound_port: null },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: null,
      system_proxy_recorded: null,
      system_proxy_available: true,
      has_nodes: true,
      selected_outbound: { tag: "node-a", outbound_type: "socks", group_now: null },
      ...tunStatus,
    });
    getSettings.mockResolvedValue(settingsFor("node-a"));

    const { container, rerender } = render(<Home active />);
    await waitFor(() => {
      expect(
        within(currentNodeRow(container)).getByText(t("home.outboundTyped", { tag: "node-a", type: "socks" })),
      ).toBeInTheDocument();
    });

    let resolveSettings: (value: unknown) => void = () => {};
    getSettings.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveSettings = resolve;
        }),
    );
    rerender(<Home active={false} />);
    rerender(<Home active />);
    await waitFor(() => {
      expect(getSettings.mock.calls.length).toBeGreaterThan(1);
    });

    writeNodesSnapshot({
      nodes: nodeList,
      selectedTag: "node-b",
      running: false,
    });
    await waitFor(() => {
      expect(
        within(currentNodeRow(container)).getByText(t("home.outboundTyped", { tag: "node-b", type: "vmess" })),
      ).toBeInTheDocument();
    });

    await act(async () => {
      resolveSettings(settingsFor("node-a"));
      await Promise.resolve();
    });

    expect(
      within(currentNodeRow(container)).getByText(t("home.outboundTyped", { tag: "node-b", type: "vmess" })),
    ).toBeInTheDocument();
    expect(
      within(currentNodeRow(container)).queryByText(t("home.outboundTyped", { tag: "node-a", type: "socks" })),
    ).toBeNull();
  });

  it("lets a later status sample replace the shared node snapshot", async () => {
    phoneShell.value = true;
    const statusFor = (tag: string, type: string, sampledAt: number) => ({
      core: { status: "stopped", message: null, inbound_host: null, inbound_port: null },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: null,
      system_proxy_recorded: null,
      system_proxy_available: true,
      sampled_at_ms: sampledAt,
      has_nodes: true,
      selected_outbound: { tag, outbound_type: type, group_now: null },
      ...tunStatus,
    });
    getStatus.mockResolvedValue(statusFor("node-a", "socks", 1_000));

    const { container } = render(<Home />);
    await waitFor(() => {
      expect(
        within(currentNodeRow(container)).getByText(t("home.outboundTyped", { tag: "node-a", type: "socks" })),
      ).toBeInTheDocument();
    });

    writeNodesSnapshot({
      nodes: [
        { tag: "node-a", outbound_type: "socks", group_now: null, group_all: null },
        { tag: "node-b", outbound_type: "vmess", group_now: null, group_all: null },
      ],
      selectedTag: "node-b",
      running: false,
    });
    await waitFor(() => {
      expect(
        within(currentNodeRow(container)).getByText(t("home.outboundTyped", { tag: "node-b", type: "vmess" })),
      ).toBeInTheDocument();
    });

    getStatus.mockResolvedValue(statusFor("node-c", "trojan", Date.now() + 60_000));
    await act(async () => {
      stateChangedHandler?.();
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(
        within(currentNodeRow(container)).getByText(t("home.outboundTyped", { tag: "node-c", type: "trojan" })),
      ).toBeInTheDocument();
    });
  });

  it("switches proxy mode and reverts when it fails", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
    });
    listNodes.mockResolvedValue([
      { tag: "node-a", outbound_type: "socks", group_now: null, group_all: null },
    ]);
    let currentMode = "rule";
    getSettings.mockImplementation(() =>
      Promise.resolve({
        mixed_listen: "127.0.0.1",
        mixed_port: 17890,
        clash_api_listen: "127.0.0.1",
        clash_api_port: 19090,
        selected_tag: "node-a",
        auto_set_system_proxy: true,
        proxy_service_enabled: false,
        allow_lan: false,
        proxy_mode: currentMode,
      }),
    );
    setProxyMode.mockImplementation((mode: string) => {
      currentMode = mode;
      return Promise.resolve();
    });

    const { container } = render(<Home />);
    const view = within(container);

    const globalButton = () => view.getByRole("radio", { name: t("home.mode.global") });
    const directButton = () => view.getByRole("radio", { name: t("home.mode.direct") });

    await waitFor(() => {
      expect(globalButton()).toBeInTheDocument();
    });
    expect(globalButton()).toHaveAttribute("data-state", "off");

    fireEvent.click(globalButton());
    await waitFor(() => {
      expect(setProxyMode).toHaveBeenCalledWith("global");
    });
    await waitFor(() => {
      expect(globalButton()).toHaveAttribute("data-state", "on");
    });

    setProxyMode.mockRejectedValue("mode switch failed");
    fireEvent.click(directButton());
    await waitFor(() => {
      expect(view.getByText("mode switch failed")).toBeInTheDocument();
    });
    await waitFor(() => {
      expect(globalButton()).toHaveAttribute("data-state", "on");
      expect(directButton()).toHaveAttribute("data-state", "off");
    });
  });

  it("shows empty-state guide and system-proxy toggle when no nodes", async () => {
    const onNavigate = vi.fn();
    const { container } = render(<Home onNavigate={onNavigate} />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByText(t("home.empty.idleTitle"))).toBeInTheDocument();
    });
    expect(memoryCard(container)).toBeInTheDocument();
    expect(view.getByText(t("home.trafficTitle"))).toBeInTheDocument();
    const power = view.getByRole("button", { name: t("home.power.startSystem") });
    expect(power).not.toBeDisabled();
    expect(power).toHaveAttribute("aria-pressed", "false");
    expect(view.queryByRole("button", { name: t("home.power.stopSystem") })).toBeNull();
    fireEvent.click(view.getByRole("button", { name: t("home.goToSubs") }));
    expect(onNavigate).toHaveBeenCalledWith("subs");
    fireEvent.click(view.getByRole("button", { name: t("home.openConnections") }));
    expect(onNavigate).toHaveBeenCalledWith("connections");
  });

  it("hides proxy-off hint when core running but proxy simply not started", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
    });
    listNodes.mockResolvedValue([
      { tag: "node-a", outbound_type: "socks", group_now: null, group_all: null },
    ]);

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("button", { name: t("home.power.startSystem") })).toBeInTheDocument();
    });
    expect(view.queryByText(t("home.warn.proxyOutOfSync"))).toBeNull();
    const power = view.getByRole("button", { name: t("home.power.startSystem") });
    expect(power).not.toBeDisabled();
    expect(power).toHaveAttribute("aria-pressed", "false");
  });

  it("shows desync hint when recorded but live check is false", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
    });
    listNodes.mockResolvedValue([
      { tag: "node-a", outbound_type: "socks", group_now: null, group_all: null },
    ]);

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("alert")).toHaveTextContent(
        t("home.warn.proxyOutOfSync"),
      );
    });
  });

  it("hides system-proxy controls when backend is unavailable", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 0,
      proxy_recovery_warning: null,
      system_proxy_applied: null,
      system_proxy_recorded: null,
      system_proxy_available: false,
      ...tunStatus,
      tun_available: false,
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByText(t("home.unsupported"))).toBeInTheDocument();
    });
    expect(view.queryByRole("button", { name: t("home.power.startSystem") })).toBeNull();
    expect(view.queryByRole("button", { name: t("home.power.stopSystem") })).toBeNull();
  });

  it("shows stop on the power toggle when disk recorded but live check is false", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
    });
    listNodes.mockResolvedValue([
      { tag: "node-a", outbound_type: "socks", group_now: null, group_all: null },
    ]);

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("button", { name: t("home.power.stopSystem") })).not.toBeDisabled();
    });
    const power = view.getByRole("button", { name: t("home.power.stopSystem") });
    expect(power).toHaveAttribute("aria-pressed", "true");
    expect(view.queryByRole("button", { name: t("home.power.startSystem") })).toBeNull();
    expect(view.getByRole("alert")).toHaveTextContent(t("home.warn.proxyOutOfSync"));
    expect(memoryCard(container)).toBeInTheDocument();
  });

  it("does not flash poll errors while power toggle start is pending", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
    let resolveStart: (() => void) | undefined;
    start.mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          resolveStart = resolve;
        }),
    );

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("button", { name: t("home.power.startSystem") })).not.toBeDisabled();
    });

    fireEvent.click(view.getByRole("button", { name: t("home.power.startSystem") }));
    await waitFor(() => {
      expect(start).toHaveBeenCalled();
    });
    expect(view.getByTestId("home-power-button")).toHaveTextContent(
      t("home.power.starting"),
    );

    getStatus.mockRejectedValue("clash api not ready");
    listNodes.mockRejectedValue("clash api not ready");
    getSettings.mockRejectedValue("clash api not ready");

    const statusCalls = getStatus.mock.calls.length;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10000);
    });

    expect(getStatus.mock.calls.length).toBe(statusCalls);
    expect(view.queryByText(/clash api not ready/i)).toBeNull();
    expect(container.querySelector(".error")).toBeNull();

    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 0,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
    });
    listNodes.mockResolvedValue([]);
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });

    resolveStart?.();
    await waitFor(() => {
      expect(start).toHaveBeenCalled();
      expect(view.queryByText(/clash api not ready/i)).toBeNull();
    });
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows TUN active state and interface on the power control", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      configured_tun: true,
      traffic_capture: "tun",
      tun_status: "enabled",
      tun_interface: "utun42",
    });
    listNodes.mockResolvedValue([
      { tag: "node-a", outbound_type: "socks", group_now: null, group_all: null },
    ]);
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: "node-a",
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: { ...tunSettings, enabled: true },
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("button", { name: t("home.power.stopTun") })).not.toBeDisabled();
    });
    const power = view.getByRole("button", { name: t("home.power.stopTun") });
    expect(power).toHaveAttribute("aria-pressed", "true");
    expect(power).toHaveTextContent(t("home.power.stop"));
    expect(view.getByTestId("home-backend-badge")).toHaveTextContent(t("home.backend.tun"));
    expect(memoryCard(container)).toBeInTheDocument();
  });

  it("shows TUN-configured subtitle when service is off", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      configured_tun: true,
    });

    const { container } = render(<Home />);
    const view = within(container);

    // The power button is enabled before the first status arrives; wait for
    // the TUN-configured status to land so the assertion cannot race the mock.
    await waitFor(() => {
      expect(view.getByRole("switch", { name: t("home.tunMode") })).toBeInTheDocument();
    });
    expect(view.getByRole("button", { name: t("home.power.startTun") })).toBeInTheDocument();
    expect(view.getByTestId("home-backend-badge")).toHaveTextContent(t("home.backend.tun"));
  });

  it("disables the power control and shows the reason when TUN is unavailable", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      configured_tun: true,
      tun_available: false,
      tun_unavailable_reason: { key: "tun.unsupportedPlatform" },
    });

    const { container } = render(<Home />);
    const view = within(container);

    // The power button renders before the first status arrives; wait for the
    // status-dependent reason text so the disabled assertion below cannot
    // race the mocked status resolution.
    await waitFor(() => {
      expect(view.getByText(t("tun.unsupportedPlatform"))).toBeInTheDocument();
    });
    const power = view.getByRole("button", { name: t("home.power.startTun") });
    expect(power).toBeDisabled();
  });

  it("hides the TUN toggle and ignores TUN state when the platform hides TUN UI", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      configured_tun: true,
      tun_available: false,
      tun_unavailable_reason: { key: "tun.unsupportedPlatform" },
      tun_ui_hidden: true,
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("button", { name: t("home.power.startSystem") })).toBeInTheDocument();
    });
    // No TUN switch on the home page, no TUN reason text anywhere.
    expect(view.queryByRole("switch", { name: t("home.tunMode") })).not.toBeInTheDocument();
    expect(container.textContent).not.toContain(t("tun.unsupportedPlatform"));
    // The power control ignores the hidden TUN desire: system proxy stays usable.
    expect(view.getByRole("button", { name: t("home.power.startSystem") })).not.toBeDisabled();
    expect(view.getByRole("button", { name: t("home.power.startSystem") })).toBeInTheDocument();
    expect(view.getByTestId("home-backend-badge")).toHaveTextContent(t("home.backend.system"));
  });

  it("colors the proxy badge from the exit probe", async () => {
    const status = {
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      has_nodes: true,
      ...tunStatus,
    };
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: "Proxies",
      auto_set_system_proxy: true,
      proxy_service_enabled: true,
      allow_lan: false,
      proxy_mode: "rule",
      probe_exit_ip: true,
      tun: tunSettings,
    });

    getStatus.mockResolvedValue({
      ...status,
      selected_outbound: {
        tag: "Proxies",
        outbound_type: "selector",
        group_now: "HK-1",
        landing_ip: "1.36.1.1",
        landing_country: "HK",
        landing_probe: "ok",
      },
    });
    const ok = render(<Home />);
    await waitFor(() => {
      expect(within(ok.container).getByTestId("home-backend-badge")).toHaveAttribute(
        "data-exit",
        "ok",
      );
    });
    const okBadge = within(ok.container).getByTestId("home-backend-badge");
    expect(okBadge).toHaveClass("text-ok");
    expect(okBadge).toHaveAttribute("title", t("home.exit.ok"));
    expect(within(ok.container).getByTestId("home-outbound-ip")).toHaveTextContent("1.36.1.1");
    expect(within(ok.container).getByTestId("landing-map")).toHaveAttribute("data-state", "located");
    ok.unmount();

    getStatus.mockResolvedValue({
      ...status,
      selected_outbound: {
        tag: "Proxies",
        outbound_type: "selector",
        group_now: "HK-1",
        landing_ip: null,
        landing_country: null,
        landing_probe: "probing",
      },
    });
    const probing = render(<Home />);
    await waitFor(() => {
      expect(within(probing.container).getByTestId("home-backend-badge")).toHaveAttribute(
        "data-exit",
        "probing",
      );
    });
    const probingBadge = within(probing.container).getByTestId("home-backend-badge");
    expect(probingBadge).toHaveClass("text-warn");
    expect(probingBadge.querySelector("span")).toHaveClass("bg-warn");
    expect(probingBadge).toHaveAttribute("title", t("home.exit.probing"));
    expect(within(probing.container).getByTestId("home-outbound-ip")).toHaveTextContent(
      t("home.landing.probing"),
    );
    expect(within(probing.container).getByTestId("landing-map")).toHaveAttribute(
      "data-state",
      "probing",
    );
    probing.unmount();

    getStatus.mockResolvedValue({
      ...status,
      selected_outbound: {
        tag: "Proxies",
        outbound_type: "selector",
        group_now: "HK-1",
        landing_ip: null,
        landing_country: null,
        landing_probe: "down",
      },
    });
    const down = render(<Home />);
    await waitFor(() => {
      expect(within(down.container).getByTestId("home-backend-badge")).toHaveAttribute(
        "data-exit",
        "down",
      );
    });
    const downBadge = within(down.container).getByTestId("home-backend-badge");
    expect(downBadge).toHaveClass("text-destructive");
    expect(downBadge.querySelector("span")).toHaveClass("bg-destructive");
    expect(downBadge).toHaveAttribute("title", t("home.exit.down"));
    const downIp = within(down.container).getByTestId("home-outbound-ip");
    expect(downIp).toHaveTextContent(t("home.landing.down"));
    expect(downIp).toHaveClass("text-destructive");
    expect(within(down.container).getByTestId("landing-map")).toHaveAttribute("data-state", "down");
  });

  it("connects and disconnects the VPN from the power button on the phone shell", async () => {
    phoneShell.value = true;
    getStatus.mockResolvedValue({
      core: {
        status: "stopped",
        message: null,
        inbound_host: null,
        inbound_port: null,
      },
      subscription_count: 0,
      proxy_recovery_warning: null,
      system_proxy_applied: null,
      system_proxy_recorded: null,
      system_proxy_available: false,
      ...tunStatus,
      tun_ui_hidden: true,
      tun_available: false,
      helper_supported: false,
      launch_at_login_supported: false,
      vpn_permission: "denied",
      tunnel_status: "stopped",
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("button", { name: t("home.power.vpnStart") })).toBeInTheDocument();
    });
    expect(container.textContent).not.toContain(t("home.unsupported"));
    expect(container.textContent).toContain(t("home.warn.vpnPermission"));
    expect(view.queryByRole("switch", { name: t("home.tunMode") })).not.toBeInTheDocument();
    expect(view.queryByRole("button", { name: t("home.copyCliProxy") })).not.toBeInTheDocument();
    expect(view.queryByRole("button", { name: t("home.installHelper") })).not.toBeInTheDocument();

    fireEvent.click(view.getByRole("button", { name: t("home.power.vpnStart") }));
    await waitFor(() => expect(start).toHaveBeenCalled());
    expect(stopSystemProxy).not.toHaveBeenCalled();
  });

  it("stops the VPN when the phone tunnel is connected", async () => {
    phoneShell.value = true;
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: null,
        inbound_port: null,
      },
      subscription_count: 0,
      proxy_recovery_warning: null,
      system_proxy_applied: null,
      system_proxy_recorded: null,
      system_proxy_available: false,
      ...tunStatus,
      tun_ui_hidden: true,
      vpn_permission: "granted",
      tunnel_status: "connected",
    });

    const { container } = render(<Home />);
    const view = within(container);
    const power = await view.findByRole("button", { name: t("home.power.vpnStop") });
    expect(power).toHaveTextContent(t("home.power.vpnStop"));
    fireEvent.click(power);
    await waitFor(() => expect(stop).toHaveBeenCalled());
    expect(stopSystemProxy).not.toHaveBeenCalled();
  });

  it("hides desktop-only Home details on mobile", async () => {
    phoneShell.value = true;
    getStatus.mockResolvedValue({
      core: {
        status: "stopped",
        message: null,
        inbound_host: null,
        inbound_port: null,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: null,
      system_proxy_recorded: null,
      system_proxy_available: true,
      has_nodes: true,
      selected_outbound: {
        tag: "Proxies",
        outbound_type: "selector",
        group_now: "HK-1",
      },
      ...tunStatus,
    });
    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByTestId("home-panel")).toBeInTheDocument();
    });
    expect(view.getByTestId("home-panel")).toHaveClass(
      "no-scrollbar",
      "overflow-y-auto",
      "overscroll-contain",
    );
    expect(view.queryByText(t("home.inboundTitle"))).toBeNull();
    expect(view.queryByText(t("home.trafficTitle"))).toBeNull();
    const statusCard = view.getByTestId("home-power-card");
    expect(within(statusCard).getByTestId("home-current-node")).toHaveTextContent(
      "Proxies → HK-1",
    );
    expect(view.queryByText(t("home.outboundTitle"))).toBeNull();
    expect(view.queryByTestId("home-outbound-ip")).toBeNull();
  });

  it("shows permission-required state with a system-proxy fallback action", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      configured_tun: true,
      tun_status: "permission_required",
      tun_error: { code: "tun.permission_required", message: "sudo" },
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: { ...tunSettings, enabled: true },
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("alert")).toHaveTextContent(t("home.warn.permissionRequired"));
    });
    installHelper.mockResolvedValue(undefined);
    start.mockResolvedValue(undefined);
    fireEvent.click(view.getByRole("button", { name: t("home.installHelper") }));
    await waitFor(() => {
      expect(installHelper).toHaveBeenCalled();
      expect(start).toHaveBeenCalled();
    });
    fireEvent.click(view.getByRole("button", { name: t("home.fallbackToSystemProxy") }));
    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          tun: expect.objectContaining({ enabled: false }),
        }),
      );
      expect(start).toHaveBeenCalled();
    });
  });

  it("shows permission-required state with one-time elevation setup when the helper is not supported", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      helper_supported: false,
      helper_installed: false,
      tun_elevation_ready: false,
      configured_tun: true,
      tun_status: "permission_required",
      tun_error: { code: "tun.permission_required", message: "task missing" },
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: { ...tunSettings, enabled: true },
    });
    ensureTunElevation.mockResolvedValue(undefined);
    start.mockResolvedValue(undefined);

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("alert")).toHaveTextContent(t("home.warn.permissionRequiredNoHelper"));
    });
    expect(view.queryByRole("button", { name: t("home.installHelper") })).not.toBeInTheDocument();
    fireEvent.click(view.getByRole("button", { name: t("home.ensureTunElevation") }));
    await waitFor(() => {
      expect(ensureTunElevation).toHaveBeenCalledTimes(1);
      expect(start).toHaveBeenCalled();
    });
  });

  it("shows recovery-required state with a recovery action, no fallback", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      configured_tun: true,
      tun_status: "recovery_required",
      tun_error: { code: "tun.recovery_required", message: "cleanup" },
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("alert")).toHaveTextContent(t("home.warn.recoveryRequired"));
    });
    expect(
      view.queryByRole("button", { name: t("home.fallbackToSystemProxy") }),
    ).toBeNull();
    fireEvent.click(view.getByRole("button", { name: t("home.retryRecovery") }));
    await waitFor(() => {
      expect(recoverTun).toHaveBeenCalled();
    });
  });

  it("toggles the TUN setting from the home page when the helper is installed", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      configured_tun: false,
      helper_installed: true,
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("switch", { name: t("home.tunMode") })).toBeInTheDocument();
    });
    const tunToggle = view.getByRole("switch", { name: t("home.tunMode") });
    expect(tunToggle).toHaveAttribute("aria-checked", "false");

    fireEvent.click(tunToggle);
    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          tun: expect.objectContaining({ enabled: true }),
        }),
      );
    });
    expect(start).not.toHaveBeenCalled();
    expect(stopSystemProxy).not.toHaveBeenCalled();
  });

  it("turning TUN on while the system proxy is live delegates to the save path", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
      configured_tun: false,
      helper_installed: true,
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: true,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(
        view.getByRole("button", { name: t("home.power.stopSystem") }),
      ).toBeInTheDocument();
    });
    const tunToggle = view.getByRole("switch", { name: t("home.tunMode") });
    expect(tunToggle).toHaveAttribute("aria-checked", "false");

    fireEvent.click(tunToggle);
    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          tun: expect.objectContaining({ enabled: true }),
        }),
      );
      // The backend save path owns the live switch and rollback.
      expect(stopSystemProxy).not.toHaveBeenCalled();
      expect(start).not.toHaveBeenCalled();
    });
  });

  it("turning TUN off while capture is live delegates to the save path", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      configured_tun: true,
      traffic_capture: "tun",
      tun_status: "enabled",
      tun_interface: "utun42",
      helper_installed: true,
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: { ...tunSettings, enabled: true },
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("switch", { name: t("home.tunMode") })).toBeInTheDocument();
    });
    const tunToggle = view.getByRole("switch", { name: t("home.tunMode") });
    expect(tunToggle).toHaveAttribute("aria-checked", "true");

    fireEvent.click(tunToggle);
    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          tun: expect.objectContaining({ enabled: false }),
        }),
      );
      // The backend save path owns the live switch and rollback.
      expect(stopSystemProxy).not.toHaveBeenCalled();
      expect(start).not.toHaveBeenCalled();
    });
  });

  it("disables the power button while the TUN switch performs a live switch", async () => {
    let releaseSave: (() => void) | undefined;
    saveSettings.mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          releaseSave = resolve;
        }),
    );
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
      helper_installed: true,
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("button", { name: t("home.power.stopSystem") })).toBeEnabled();
    });
    fireEvent.click(view.getByRole("switch", { name: t("home.tunMode") }));

    expect(
      view.getByRole("button", { name: t("home.power.stopSystem") }),
    ).toBeDisabled();
    expect(view.getByTestId("home-power-button")).toHaveTextContent(
      t("home.power.switching"),
    );
    expect(container.textContent).not.toContain(t("home.power.busy"));
    expect(view.getByRole("switch", { name: t("home.tunMode") })).toBeDisabled();
    expect(view.getByRole("switch", { name: t("home.tunMode") })).toHaveAttribute(
      "aria-checked",
      "true",
    );

    releaseSave?.();
    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalled();
    });
    expect(stopSystemProxy).not.toHaveBeenCalled();
    expect(start).not.toHaveBeenCalled();
    await waitFor(() => {
      expect(view.getByRole("switch", { name: t("home.tunMode") })).toBeEnabled();
    });
    expect(view.getByTestId("home-power-button")).not.toHaveTextContent(
      t("home.power.switching"),
    );
    expect(container.textContent).not.toContain(t("home.power.busy"));
  });

  it("reflects the TUN toggle optimistically and snaps back when the save is not committed", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      configured_tun: false,
      helper_installed: true,
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("switch", { name: t("home.tunMode") })).toBeInTheDocument();
    });
    const tunToggle = view.getByRole("switch", { name: t("home.tunMode") });
    expect(tunToggle).toHaveAttribute("aria-checked", "false");

    // The toggle reflects the intent immediately instead of waiting for the
    // next 2s status poll.
    fireEvent.click(tunToggle);
    expect(tunToggle).toHaveAttribute("aria-checked", "true");
    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          tun: expect.objectContaining({ enabled: true }),
        }),
      );
    });

    // The post-action refresh reports the committed value; the backend still
    // says TUN is not configured, so the toggle snaps back.
    await waitFor(() => {
      expect(tunToggle).toHaveAttribute("aria-checked", "false");
    });
  });

  it("enables TUN via the one-time scheduled-task elevation on the home page", async () => {
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      helper_supported: false,
      helper_installed: false,
      tun_elevation_ready: false,
    });
    ensureTunElevation.mockResolvedValue(undefined);

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("switch", { name: t("home.tunMode") })).toBeInTheDocument();
    });
    const tunToggle = view.getByRole("switch", { name: t("home.tunMode") });

    // Windows (plan B): the one-time elevation component is installed
    // (single UAC) and the TUN-on desire is saved for the backend to apply —
    // no dialog, no installHelper, no app relaunch, and with the service off
    // the live proxy is not started from this switch.
    fireEvent.click(tunToggle);
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
    expect(installHelper).not.toHaveBeenCalled();
    await waitFor(() => {
      expect(ensureTunElevation).toHaveBeenCalledTimes(1);
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          tun: expect.objectContaining({ enabled: true }),
        }),
      );
      expect(start).not.toHaveBeenCalled();
    });
  });

  it("skips the one-time elevation on the home page when the scheduled task is ready", async () => {
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      helper_supported: false,
      helper_installed: false,
      tun_elevation_ready: true,
    });
    ensureTunElevation.mockResolvedValue(undefined);

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("switch", { name: t("home.tunMode") })).toBeInTheDocument();
    });
    fireEvent.click(view.getByRole("switch", { name: t("home.tunMode") }));
    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          tun: expect.objectContaining({ enabled: true }),
        }),
      );
    });
    expect(ensureTunElevation).not.toHaveBeenCalled();
    expect(start).not.toHaveBeenCalled();
  });

  it("reports a cancelled one-time elevation on the home page", async () => {
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      helper_supported: false,
      helper_installed: false,
      tun_elevation_ready: false,
    });
    ensureTunElevation.mockRejectedValue("tun.elevation_cancelled: x");

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("switch", { name: t("home.tunMode") })).toBeInTheDocument();
    });
    const tunToggle = view.getByRole("switch", { name: t("home.tunMode") });

    // Cancelled: nothing was persisted or started, the error surfaces.
    fireEvent.click(tunToggle);
    await waitFor(() => {
      expect(container.textContent).toContain("tun.elevation_cancelled");
    });
    expect(saveSettings).not.toHaveBeenCalled();
    expect(start).not.toHaveBeenCalled();
    expect(tunToggle).toHaveAttribute("aria-checked", "false");
  });

  it("prompts helper install before enabling TUN on the home page", async () => {
    installHelper.mockResolvedValue(undefined);
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("switch", { name: t("home.tunMode") })).toBeInTheDocument();
    });
    const tunToggle = view.getByRole("switch", { name: t("home.tunMode") });

    // No helper: dialog appears, nothing is saved.
    fireEvent.click(tunToggle);
    expect(screen.getByRole("alertdialog")).toBeInTheDocument();
    expect(saveSettings).not.toHaveBeenCalled();

    // Cancel: dialog closes, still nothing saved.
    fireEvent.click(screen.getByRole("button", { name: t("common.cancel") }));
    await waitFor(() => {
      expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
    });
    expect(saveSettings).not.toHaveBeenCalled();

    // Confirm: install runs, then the TUN-on setting is saved.
    fireEvent.click(tunToggle);
    fireEvent.click(screen.getByRole("button", { name: t("tunDialog.installAndEnable") }));
    await waitFor(() => {
      expect(installHelper).toHaveBeenCalledTimes(1);
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          tun: expect.objectContaining({ enabled: true }),
        }),
      );
    });
  });

  it("updates a stale helper before switching to TUN on the home page", async () => {
    installHelper.mockResolvedValue(undefined);
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: true,
      allow_lan: false,
      proxy_mode: "rule",
      tun: tunSettings,
    });
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
      configured_tun: false,
      helper_installed: true,
      helper_stale: true,
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("switch", { name: t("home.tunMode") })).toBeEnabled();
    });
    fireEvent.click(view.getByRole("switch", { name: t("home.tunMode") }));

    // Stale helper: guide through the update before touching the live backend.
    expect(screen.getByRole("alertdialog")).toHaveTextContent(
      t("tunDialog.updateTitle"),
    );
    expect(saveSettings).not.toHaveBeenCalled();
    expect(stopSystemProxy).not.toHaveBeenCalled();

    fireEvent.click(
      screen.getByRole("button", { name: t("tunDialog.updateAndEnable") }),
    );
    await waitFor(() => {
      expect(installHelper).toHaveBeenCalledTimes(1);
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          tun: expect.objectContaining({ enabled: true }),
        }),
      );
    });
    expect(stopSystemProxy).not.toHaveBeenCalled();
    expect(start).not.toHaveBeenCalled();
  });

  it("updates a stale helper before starting TUN from the power button", async () => {
    installHelper.mockResolvedValue(undefined);
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: true,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: { ...tunSettings, enabled: true },
    });
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: false,
      system_proxy_recorded: false,
      system_proxy_available: true,
      ...tunStatus,
      configured_tun: true,
      helper_installed: true,
      helper_stale: true,
    });

    const { container } = render(<Home />);
    const view = within(container);

    await waitFor(() => {
      expect(
        view.getByRole("button", { name: t("home.power.startTun") }),
      ).toBeInTheDocument();
    });
    fireEvent.click(
      view.getByRole("button", { name: t("home.power.startTun") }),
    );

    expect(screen.getByRole("alertdialog")).toHaveTextContent(
      t("tunDialog.updateTitle"),
    );
    expect(start).not.toHaveBeenCalled();

    fireEvent.click(
      screen.getByRole("button", { name: t("tunDialog.updateAndEnable") }),
    );
    await waitFor(() => {
      expect(installHelper).toHaveBeenCalledTimes(1);
      expect(start).toHaveBeenCalled();
    });
  });

  it("copies the session proxy command through the Rust command", async () => {
    copyProxyCommand.mockResolvedValue(undefined);
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
    });

    const { container } = render(<Home />);
    const view = within(container);
    await waitFor(() => {
      expect(
        view.getByRole("button", { name: t("home.copyCliProxy") }),
      ).toBeInTheDocument();
    });
    fireEvent.click(view.getByRole("button", { name: t("home.copyCliProxy") }));
    await waitFor(() => {
      expect(copyProxyCommand).toHaveBeenCalledTimes(1);
    });
    await waitFor(() => {
      expect(
        view.getByRole("button", { name: t("home.copyCliProxy") }),
      ).toHaveTextContent(t("home.copyCliProxyCopied"));
    });
  });

  it("surfaces a clipboard failure from the proxy-status card", async () => {
    copyProxyCommand.mockRejectedValue(
      new Error("copy proxy command: no clipboard tool"),
    );
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
    });

    const { container } = render(<Home />);
    const view = within(container);
    await waitFor(() => {
      expect(
        view.getByRole("button", { name: t("home.copyCliProxy") }),
      ).toBeInTheDocument();
    });
    fireEvent.click(view.getByRole("button", { name: t("home.copyCliProxy") }));
    await waitFor(() => {
      expect(view.getByText(/no clipboard tool/)).toBeInTheDocument();
    });
    // The card must not claim success.
    expect(
      view.getByRole("button", { name: t("home.copyCliProxy") }),
    ).not.toHaveTextContent(t("home.copyCliProxyCopied"));
  });

  it("opens a proxy terminal from the proxy-status card", async () => {
    openProxyTerminal.mockResolvedValue(undefined);
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      ...tunStatus,
    });

    const { container } = render(<Home />);
    const view = within(container);
    await waitFor(() => {
      expect(
        view.getByRole("button", { name: t("home.openCliProxy") }),
      ).toBeInTheDocument();
    });
    fireEvent.click(view.getByRole("button", { name: t("home.openCliProxy") }));
    await waitFor(() => {
      expect(openProxyTerminal).toHaveBeenCalledTimes(1);
    });
  });

  it("shows landing map states, selectable operational values, and opens the expanded map dialog", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      has_nodes: true,
      selected_outbound: {
        tag: "Proxies",
        outbound_type: "selector",
        group_now: "US-1",
        landing_ip: "203.0.113.42",
        landing_country: "US",
        origin_ip: "198.51.100.7",
        origin_country: "CN",
      },
      ...tunStatus,
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: "Proxies",
      auto_set_system_proxy: true,
      proxy_service_enabled: true,
      allow_lan: false,
      proxy_mode: "rule",
      probe_exit_ip: true,
    });

    const { container } = render(<Home />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByTestId("landing-map")).toHaveAttribute("data-state", "located");
    });
    expect(view.getByTestId("home-outbound-ip")).toHaveAttribute("data-selectable");
    expect(view.getByTestId("home-inbound-address")).toHaveAttribute("data-selectable");
    expect(view.getByTestId("home-allow-lan")).toHaveAttribute("aria-checked", "false");

    fireEvent.click(view.getByTestId("home-landing-expand"));
    const dialog = await screen.findByTestId("landing-map-dialog");
    expect(within(dialog).getByTestId("landing-map-user")).toHaveAttribute("data-country", "CN");
    expect(within(dialog).getByTestId("landing-map-exit")).toHaveAttribute("data-country", "US");
    expect(within(dialog).getByTestId("landing-map-exit-label")).toHaveTextContent("203.0.113.42");
  });

  it("shows probing and off landing map states when exit IP is absent", async () => {
    getStatus.mockResolvedValue({
      core: {
        status: "running",
        message: null,
        inbound_host: "127.0.0.1",
        inbound_port: 17890,
      },
      subscription_count: 1,
      proxy_recovery_warning: null,
      system_proxy_applied: true,
      system_proxy_recorded: true,
      system_proxy_available: true,
      has_nodes: true,
      selected_outbound: {
        tag: "Proxies",
        outbound_type: "selector",
        group_now: "US-1",
        landing_ip: null,
        landing_country: null,
      },
      ...tunStatus,
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: "Proxies",
      auto_set_system_proxy: true,
      proxy_service_enabled: true,
      allow_lan: false,
      proxy_mode: "rule",
      probe_exit_ip: false,
    });

    const { container } = render(<Home />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByTestId("landing-map")).toHaveAttribute("data-state", "off");
    });
    expect(view.getByTestId("home-outbound-ip")).toHaveTextContent(t("home.landing.off"));
  });
});
