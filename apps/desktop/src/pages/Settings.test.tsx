// SPDX-License-Identifier: GPL-3.0-or-later

import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { THEME_STORAGE_KEY } from "../lib/theme";
import {
  LANGUAGE_LABELS,
  LANGUAGE_STORAGE_KEY,
  persistLanguagePreference,
  t,
  isMessageKey,
} from "../lib/i18n";
import { pickSelectOption } from "@/test/pickSelect";
import { Settings } from "./Settings";
import { RuntimeStoreProvider } from "../lib/runtimeStore";
import { APP_VERSION } from "../lib/appVersion";

const phoneShell = vi.hoisted(() => ({ value: false }));

vi.mock("@platform/shell", () => ({
  isPhoneShell: () => phoneShell.value,
}));

const getSettings = vi.fn();
const getStatus = vi.fn();
const saveSettings = vi.fn();
const installHelper = vi.fn();
const uninstallHelper = vi.fn();
const relaunchElevatedForTun = vi.fn();
const ensureTunElevation = vi.fn();
const start = vi.fn();
const checkAppUpdate = vi.fn();
const installAppUpdate = vi.fn();
const openAppDownload = vi.fn();
const openProjectPage = vi.fn();
const requestBatteryExemption = vi.fn();
const openNetworkSettings = vi.fn();
const openVpnSettings = vi.fn();
const exportCoreLog = vi.fn();
const listenCoreStatusChanged = vi.fn().mockResolvedValue(() => {});
const listenWindowHidden = vi.fn().mockResolvedValue(() => {});
const listenWindowShown = vi.fn().mockResolvedValue(() => {});
const listenStateChanged = vi.fn().mockResolvedValue(() => {});
let stateChangedHandler: (() => void) | null = null;

vi.mock("../api/client", () => ({
  api: {
    getSettings: (...args: unknown[]) => getSettings(...args),
    getStatus: (...args: unknown[]) => getStatus(...args),
    saveSettings: (...args: unknown[]) => saveSettings(...args),
    checkAppUpdate: (...args: unknown[]) => checkAppUpdate(...args),
    recordUpdatePrompt: vi.fn(),
    recordAppUpdateCheck: vi.fn(),
    skipAppUpdate: vi.fn(),
    installAppUpdate: (...args: unknown[]) => installAppUpdate(...args),
    openAppDownload: (...args: unknown[]) => openAppDownload(...args),
    requestBatteryExemption: (...args: unknown[]) =>
      requestBatteryExemption(...args),
    openNetworkSettings: (...args: unknown[]) => openNetworkSettings(...args),
    openVpnSettings: (...args: unknown[]) => openVpnSettings(...args),
    exportCoreLog: (...args: unknown[]) => exportCoreLog(...args),
    listenAppUpdateProgress: vi.fn().mockResolvedValue(() => {}),
    listenCoreStatusChanged: (...args: unknown[]) =>
      listenCoreStatusChanged(...args),
    listenWindowHidden: (...args: unknown[]) => listenWindowHidden(...args),
    listenWindowShown: (...args: unknown[]) => listenWindowShown(...args),
    listenStateChanged: (...args: unknown[]) => listenStateChanged(...args),
    installHelper: (...args: unknown[]) => installHelper(...args),
    uninstallHelper: (...args: unknown[]) => uninstallHelper(...args),
    relaunchElevatedForTun: (...args: unknown[]) =>
      relaunchElevatedForTun(...args),
    ensureTunElevation: (...args: unknown[]) => ensureTunElevation(...args),
    start: (...args: unknown[]) => start(...args),
    revealDataDir: vi.fn(),
    openProjectPage: (...args: unknown[]) => openProjectPage(...args),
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

const defaultStatus = {
  core: { status: "stopped", message: null, inbound_host: null, inbound_port: null },
  subscription_count: 0,
  proxy_recovery_warning: null,
  system_proxy_applied: null,
  system_proxy_recorded: null,
  system_proxy_available: true,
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
  tray_display_supported: false,
} as const;

describe("Settings", () => {
  beforeEach(() => {
    phoneShell.value = false;
    stateChangedHandler = null;
    vi.clearAllMocks();
    listenStateChanged.mockImplementation((handler: () => void) => {
      stateChangedHandler = handler;
      return Promise.resolve(() => {});
    });
    saveSettings.mockResolvedValue(undefined);
    window.localStorage.removeItem(THEME_STORAGE_KEY);
    document.documentElement.classList.remove("dark");
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: false,
      proxy_service_enabled: false,
      allow_lan: false,
      ipv6: true,
      prefer_ipv6: false,
      proxy_mode: "rule",
      language: "system",
      check_app_updates: true,
      probe_exit_ip: true,
      tray_display_mode: "icon_and_speed",
      launch_at_login: false,
      tun: tunSettings,
    });
    getStatus.mockResolvedValue({ ...defaultStatus });
    checkAppUpdate.mockResolvedValue({
      available: false,
      version: null,
      notes: null,
      skipped: false,
      should_prompt: false,
    });
    installAppUpdate.mockResolvedValue(undefined);
    openProjectPage.mockResolvedValue(undefined);
  });

  it("auto-saves only valid settings and blocks invalid ones", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByDisplayValue("17890")).toBeInTheDocument();
    });

    const portInput = view.getByDisplayValue("17890");
    fireEvent.change(portInput, { target: { value: "80" } });

    await waitFor(
      () => {
        expect(container.textContent).toContain("1024");
        expect(saveSettings).not.toHaveBeenCalled();
      },
      { timeout: 2000 },
    );

    fireEvent.change(portInput, { target: { value: "18080" } });
    await waitFor(
      () => {
        expect(saveSettings).toHaveBeenCalledWith(
          expect.objectContaining({ mixed_port: 18080 }),
        );
        const patch = saveSettings.mock.calls[0][0] as {
          tun?: { enabled?: boolean };
        };
        expect(patch.tun?.enabled).toBeUndefined();
      },
      { timeout: 2000 },
    );
  });

  it("confirms a successful save with the capsule toast", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.allowLan"))).toBeInTheDocument();
    });

    fireEvent.click(view.getByLabelText(t("settings.allowLan")));

    await waitFor(
      () => {
        expect(saveSettings).toHaveBeenCalledWith(
          expect.objectContaining({ allow_lan: true }),
        );
        expect(view.getByTestId("capsule-toast")).toHaveTextContent(
          t("common.saved"),
        );
      },
      { timeout: 2000 },
    );
  });

  it("reports a failed save with the error capsule", async () => {
    saveSettings.mockRejectedValue("disk full");
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.allowLan"))).toBeInTheDocument();
    });

    fireEvent.click(view.getByLabelText(t("settings.allowLan")));

    await waitFor(
      () => {
        expect(saveSettings).toHaveBeenCalled();
        expect(view.getByTestId("error-toast")).toHaveTextContent("disk full");
        expect(view.getByTestId("capsule-toast")).toHaveTextContent("disk full");
      },
      { timeout: 2000 },
    );
    expect(container.textContent).not.toContain(t("common.saved"));
  });

  it("blocks invalid listen address from being saved", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getAllByDisplayValue("127.0.0.1").length).toBeGreaterThan(0);
    });

    const listenInputs = view.getAllByDisplayValue("127.0.0.1");
    fireEvent.change(listenInputs[0], { target: { value: "0.0.0.0" } });

    await waitFor(
      () => {
        expect(container.textContent).toContain("loopback");
        expect(saveSettings).not.toHaveBeenCalled();
      },
      { timeout: 2000 },
    );
  });

  it("allows non-loopback mixed listen when allow_lan is on", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.allowLan"))).toBeInTheDocument();
    });

    fireEvent.click(view.getByLabelText(t("settings.allowLan")));

    await waitFor(() => {
      expect(view.getByLabelText(t("settings.mixedListen"))).toBeDisabled();
    });

    fireEvent.change(view.getByLabelText(t("settings.mixedPort")), {
      target: { value: "17990" },
    });

    await waitFor(
      () => {
        expect(saveSettings).toHaveBeenCalledWith(
          expect.objectContaining({
            allow_lan: true,
            mixed_port: 17990,
          }),
        );
        expect(container.textContent).not.toContain("loopback");
      },
      { timeout: 2000 },
    );
  });

  it("saves the IPv6 support and preference switches", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.ipv6Enable"))).toBeInTheDocument();
    });

    const enable = view.getByLabelText(t("settings.ipv6Enable"));
    const prefer = view.getByLabelText(t("settings.preferIpv6"));
    expect(enable).toBeChecked();
    expect(prefer).not.toBeChecked();

    fireEvent.click(prefer);
    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({ prefer_ipv6: true }),
      );
    });

    fireEvent.click(enable);
    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({ ipv6: false, prefer_ipv6: false }),
      );
    });
    expect(prefer).not.toBeChecked();
    expect(prefer).toBeDisabled();
  });

  it("explains that Windows TUN ignores the IPv6 switches", async () => {
    getStatus.mockResolvedValue({
      ...defaultStatus,
      tun_ipv6_disabled: true,
    });
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText(t("settings.ipv6TunIpv4Only"))).toBeInTheDocument();
    });
  });

  it("hides the Windows TUN IPv6 note when TUN is not usable", async () => {
    getStatus.mockResolvedValue({
      ...defaultStatus,
      tun_ipv6_disabled: true,
      tun_ui_hidden: true,
    });
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.ipv6Enable"))).toBeInTheDocument();
    });
    expect(
      view.queryByText(t("settings.ipv6TunIpv4Only")),
    ).not.toBeInTheDocument();
  });

  it("hides the Windows TUN IPv6 note when TUN is unavailable", async () => {
    getStatus.mockResolvedValue({
      ...defaultStatus,
      tun_ipv6_disabled: true,
      tun_available: false,
    });
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.ipv6Enable"))).toBeInTheDocument();
    });
    expect(
      view.queryByText(t("settings.ipv6TunIpv4Only")),
    ).not.toBeInTheDocument();
  });

  it("keeps the data folder in its own card", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText(t("settings.openDataDir"))).toBeInTheDocument();
    });
    const inboundCard = view
      .getByText(t("settings.inbound"))
      .closest('[data-slot="card"]');
    expect(inboundCard).toBeTruthy();
    expect(
      within(inboundCard as HTMLElement).queryByText(t("settings.openDataDir")),
    ).toBeNull();
    const dataCard = view
      .getByText(t("settings.data"))
      .closest('[data-slot="card"]');
    expect(dataCard).toBeTruthy();
    expect(
      within(dataCard as HTMLElement).getByText(t("settings.openDataDir")),
    ).toBeInTheDocument();
    expect(within(dataCard as HTMLElement).queryByRole("switch")).toBeNull();
  });

  it("leaves the app-owned Clash API port out of the form and the patch", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.mixedPort"))).toBeInTheDocument();
    });
    expect(view.queryByDisplayValue("19090")).toBeNull();

    // A mixed port equal to the hidden Clash API port is not a form error:
    // the backend moves the Clash API off it.
    fireEvent.change(view.getByLabelText(t("settings.mixedPort")), {
      target: { value: "19090" },
    });
    await waitFor(
      () => expect(saveSettings).toHaveBeenCalledWith({ mixed_port: 19090 }),
      { timeout: 2000 },
    );
  });

  it("does not save anything before settings load completes", async () => {
    let resolveSettings: (value: unknown) => void = () => {};
    getSettings.mockReturnValue(
      new Promise((resolve) => {
        resolveSettings = resolve;
      }),
    );

    const { container } = render(<Settings />);
    const view = within(container);

    const mixedInput = await view.findByLabelText(t("settings.mixedListen"));
    const language = view.getByRole("combobox", { name: t("settings.language") });
    expect(mixedInput).toBeDisabled();
    expect(language).toBeDisabled();

    resolveSettings({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: false,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      language: "system",
      check_app_updates: true,
      probe_exit_ip: true,
      tray_display_mode: "icon_and_speed",
      tun: tunSettings,
    });

    await waitFor(() => {
      expect(mixedInput).not.toBeDisabled();
    });
    expect(language).not.toBeDisabled();
    // Opening the page never writes the just-loaded snapshot back.
    await new Promise((resolve) => setTimeout(resolve, 600));
    expect(saveSettings).not.toHaveBeenCalled();
  });

  it("stays read-only when settings load fails", async () => {
    getSettings.mockRejectedValue("load failed");

    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() => {
      expect(container.textContent).toContain("load failed");
    });

    const mixedInput = view.getByLabelText(t("settings.mixedListen"));
    expect(mixedInput).toBeDisabled();
    expect(view.getByRole("combobox", { name: t("settings.language") })).toBeDisabled();
    expect(saveSettings).not.toHaveBeenCalled();
  });

  it("reloads settings when the panel becomes active again", async () => {
    const initial = {
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: false,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule" as const,
      language: "system" as const,
      check_app_updates: true,
      probe_exit_ip: true,
      tray_display_mode: "icon_and_speed",
      tun: tunSettings,
    };
    const updated = { ...initial, mixed_port: 17900, proxy_mode: "global" as const };
    getSettings.mockResolvedValueOnce(initial).mockResolvedValueOnce(updated);

    const { container, rerender } = render(<Settings active />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByDisplayValue("17890")).toBeInTheDocument();
    });

    rerender(<Settings active={false} />);
    expect(view.getByLabelText(t("settings.mixedListen"))).toBeDisabled();
    rerender(<Settings active />);

    await waitFor(() => {
      expect(view.getByDisplayValue("17900")).toBeInTheDocument();
    });
    expect(getSettings).toHaveBeenCalledTimes(2);
  });

  it("defaults appearance to follow the system and applies immediately", async () => {
    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("combobox", { name: t("settings.theme") })).toHaveTextContent(
        t("settings.appearance.system"),
      );
    });
    // The card keeps a section title next to the per-control field labels.
    expect(view.getByText(t("settings.appearance"))).toBeInTheDocument();
    const theme = view.getByRole("combobox", { name: t("settings.theme") });

    await pickSelectOption(theme, t("settings.appearance.light"));
    expect(theme).toHaveTextContent(t("settings.appearance.light"));
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe("light");
    expect(document.documentElement.classList.contains("dark")).toBe(false);
    expect(saveSettings).not.toHaveBeenCalled();

    await pickSelectOption(theme, t("settings.appearance.dark"));
    expect(document.documentElement.classList.contains("dark")).toBe(true);
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe("dark");
    expect(saveSettings).not.toHaveBeenCalled();

    await pickSelectOption(theme, t("settings.appearance.system"));
    expect(theme).toHaveTextContent(t("settings.appearance.system"));
    expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe("system");
    expect(saveSettings).not.toHaveBeenCalled();
  });

  it("hides the menu bar item when the platform does not support it", async () => {
    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() =>
      expect(view.getByRole("combobox", { name: t("settings.language") })).toBeInTheDocument(),
    );
    expect(view.queryByRole("combobox", { name: t("settings.tray") })).toBeNull();
  });

  it("persists the menu bar item mode when the platform supports it", async () => {
    getStatus.mockResolvedValue({ ...defaultStatus, tray_display_supported: true });
    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() =>
      expect(view.getByRole("combobox", { name: t("settings.tray") })).toBeInTheDocument(),
    );
    const tray = view.getByRole("combobox", { name: t("settings.tray") });
    expect(tray).toHaveTextContent(t("settings.trayIconAndSpeed"));

    await pickSelectOption(tray, t("settings.traySpeedOnly"));
    await waitFor(
      () =>
        expect(saveSettings).toHaveBeenCalledWith(
          expect.objectContaining({ tray_display_mode: "speed" }),
        ),
      { timeout: 2000 },
    );
  });

  it("orders the settings cards", async () => {
    getStatus.mockResolvedValue({ ...defaultStatus, tray_display_supported: true });
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() =>
      expect(view.getByRole("combobox", { name: t("settings.tray") })).toBeInTheDocument(),
    );

    const titles = Array.from(
      view
        .getByTestId("settings-stack")
        .querySelectorAll("[data-slot='card-title']"),
    ).map((node) => node.textContent);

    expect(titles).toEqual([
      t("settings.appearance"),
      t("settings.inbound"),
      t("settings.ipv6"),
      t("settings.tun"),
      t("settings.startup"),
      t("settings.update"),
      t("settings.data"),
    ]);
  });

  it("hides desktop-only settings on the phone shell", async () => {
    phoneShell.value = true;
    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByText(t("settings.appearance"))).toBeInTheDocument();
    });
    expect(view.queryByText(t("settings.inbound"))).not.toBeInTheDocument();
    expect(view.getByText(t("settings.update"))).toBeInTheDocument();
    expect(
      view.queryByRole("button", { name: t("settings.updateInstall") }),
    ).not.toBeInTheDocument();
    const titles = Array.from(
      view
        .getByTestId("settings-stack")
        .querySelectorAll("[data-slot='card-title']"),
    ).map((node) => node.textContent);
    expect(titles).toContain(t("settings.system"));
    expect(view.getByRole("button", { name: t("settings.alwaysOnAction") })).toBeInTheDocument();
    // No reachable data folder on the phone.
    expect(view.queryByText(t("settings.data"))).not.toBeInTheDocument();
    expect(view.queryByText(t("settings.openDataDir"))).not.toBeInTheDocument();
  });

  it("exports the core log from the phone Logs card", async () => {
    phoneShell.value = true;
    exportCoreLog.mockResolvedValueOnce("cancelled").mockResolvedValueOnce("saved");
    const { container } = render(<Settings />);
    const view = within(container);
    const button = await view.findByRole("button", { name: t("settings.exportLogs") });
    expect(view.getByText(t("settings.logs"))).toBeInTheDocument();

    // A dismissed save dialog is not reported as exported.
    fireEvent.click(button);
    await waitFor(() => expect(exportCoreLog).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(button).toBeEnabled());
    expect(view.queryByText(t("settings.exportLogsSaved"))).not.toBeInTheDocument();

    fireEvent.click(button);
    expect(await view.findByText(t("settings.exportLogsSaved"))).toBeInTheDocument();
  });

  it("has no Logs card on the desktop", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    await view.findByText(t("settings.appearance"));
    expect(view.queryByRole("button", { name: t("settings.exportLogs") })).not.toBeInTheDocument();
  });

  it("offers battery optimization and private DNS actions, and installs the APK", async () => {
    phoneShell.value = true;
    getStatus.mockResolvedValue({
      ...defaultStatus,
      battery_unrestricted: false,
      private_dns_strict: true,
      always_on_vpn: false,
    });
    openAppDownload.mockResolvedValue(undefined);
    requestBatteryExemption.mockResolvedValue(undefined);
    openNetworkSettings.mockResolvedValue(undefined);
    const { container } = render(
      <Settings
        availableUpdate={{
          available: true,
          version: "0.1.16",
          notes: null,
          skipped: false,
          should_prompt: false,
        }}
      />,
    );
    const view = within(container);

    await waitFor(() => {
      expect(view.getByText(t("settings.batteryTitle"))).toBeInTheDocument();
    });
    expect(view.getByText(t("settings.privateDnsTitle"))).toBeInTheDocument();
    fireEvent.click(view.getByRole("button", { name: t("settings.batteryAction") }));
    await waitFor(() => expect(requestBatteryExemption).toHaveBeenCalled());
    fireEvent.click(view.getByRole("button", { name: t("settings.privateDnsAction") }));
    await waitFor(() => expect(openNetworkSettings).toHaveBeenCalled());
    fireEvent.click(view.getByRole("button", { name: t("settings.updateInstall") }));
    await waitFor(() => expect(installAppUpdate).toHaveBeenCalled());
    expect(openAppDownload).not.toHaveBeenCalled();
  });

  it("opens the browser download page when in-app updates are unsupported (Linux .deb)", async () => {
    getStatus.mockResolvedValue({
      ...defaultStatus,
      in_app_update_supported: false,
    });
    openAppDownload.mockResolvedValue(undefined);
    const { container } = render(
      <Settings
        availableUpdate={{
          available: true,
          version: "0.5.0",
          notes: null,
          skipped: false,
          should_prompt: false,
        }}
      />,
    );
    const view = within(container);
    const downloadBtn = await view.findByRole("button", {
      name: t("settings.updateDownload"),
    });
    expect(
      view.queryByRole("button", { name: t("settings.updateInstall") }),
    ).not.toBeInTheDocument();
    fireEvent.click(downloadBtn);
    await waitFor(() => expect(openAppDownload).toHaveBeenCalled());
    expect(installAppUpdate).not.toHaveBeenCalled();
  });

  it("re-enables update controls after the phone installer accepts the APK", async () => {
    phoneShell.value = true;
    let resolveInstall: () => void = () => {};
    installAppUpdate.mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          resolveInstall = resolve;
        }),
    );
    const { container } = render(
      <Settings
        availableUpdate={{
          available: true,
          version: "0.1.16",
          notes: null,
          skipped: false,
          should_prompt: false,
        }}
      />,
    );
    const view = within(container);
    const install = await view.findByRole("button", {
      name: t("settings.updateInstall"),
    });
    await waitFor(() => expect(install).toBeEnabled());

    fireEvent.click(install);
    await waitFor(() => expect(install).toBeDisabled());
    expect(container.textContent).toContain(t("update.installing"));

    await act(async () => {
      resolveInstall();
    });
    await waitFor(() => expect(install).toBeEnabled());
    expect(container.textContent).not.toContain(t("update.installing"));
    expect(view.getByRole("button", { name: t("settings.updateCheck") })).toBeEnabled();
  });

  it("persists the login item through its own save path", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    const toggle = await view.findByRole("switch", {
      name: t("settings.launchAtLogin"),
    });
    await waitFor(() => expect(toggle).not.toBeDisabled());

    fireEvent.click(toggle);

    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith({ launch_at_login: true });
      expect(toggle).toHaveAttribute("aria-checked", "true");
    });
  });

  it("rolls the login-item switch back when the OS write is refused", async () => {
    saveSettings.mockRejectedValueOnce(
      "app.autostart_failed: write ~/Library/LaunchAgents/com.yilong-musk.icebox.plist: permission denied",
    );
    const { container } = render(<Settings />);
    const view = within(container);
    const toggle = await view.findByRole("switch", {
      name: t("settings.launchAtLogin"),
    });
    await waitFor(() => expect(toggle).not.toBeDisabled());

    fireEvent.click(toggle);

    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith({ launch_at_login: true });
      expect(toggle).toHaveAttribute("aria-checked", "false");
      expect(container.textContent).toContain("app.autostart_failed");
    });
    // The refused write must not be reported as a saved settings change.
    expect(container.textContent).not.toContain(t("common.saved"));
  });

  it("hides the login-item card where the OS has no entry to register", async () => {
    getStatus.mockResolvedValue({
      ...defaultStatus,
      launch_at_login_supported: false,
    });
    const { container } = render(<Settings />);
    const view = within(container);
    // The language pick un-disables when settings and status are loaded.
    const language = await view.findByRole("combobox", { name: t("settings.language") });
    await waitFor(() => expect(language).not.toBeDisabled());

    expect(
      view.queryByRole("switch", { name: t("settings.launchAtLogin") }),
    ).toBeNull();
  });

  it("defaults language to the system locale and persists changes", async () => {
    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("combobox", { name: t("settings.language") })).toBeInTheDocument();
    });
    const language = view.getByRole("combobox", { name: t("settings.language") });
    expect(language).toHaveTextContent(t("settings.language.system"));

    await pickSelectOption(language, LANGUAGE_LABELS.en);
    expect(language).toHaveTextContent(LANGUAGE_LABELS.en);
    expect(window.localStorage.getItem(LANGUAGE_STORAGE_KEY)).toBe("en");
    expect(document.documentElement.lang).toBe("en");
    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({ language: "en" }),
      );
    });

    await pickSelectOption(language, LANGUAGE_LABELS.zh);
    expect(language).toHaveTextContent(LANGUAGE_LABELS.zh);
    expect(window.localStorage.getItem(LANGUAGE_STORAGE_KEY)).toBe("zh");
    expect(document.documentElement.lang).toBe("zh");
  });

  it("flushes a pending language save before the panel becomes inactive", async () => {
    const { container, rerender } = render(<Settings active />);
    const view = within(container);

    const language = await view.findByRole("combobox", { name: t("settings.language") });
    await waitFor(() => expect(language).not.toBeDisabled());
    await pickSelectOption(language, LANGUAGE_LABELS.en);
    rerender(<Settings active={false} />);

    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({ language: "en" }),
      );
    });
  });

  it("applies the stored settings language after load", async () => {
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: false,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      language: "en",
      check_app_updates: true,
      probe_exit_ip: true,
      tray_display_mode: "icon_and_speed",
      tun: tunSettings,
    });
    render(<Settings />);
    await waitFor(() => {
      expect(window.localStorage.getItem(LANGUAGE_STORAGE_KEY)).toBe("en");
    });
    expect(document.documentElement.lang).toBe("en");
    // Rendering stays Chinese-free: the nav/labels resolve through the
    // current language, so the settings panel shows English text.
    expect(document.body.textContent).toContain(t("settings.theme"));
    expect(document.body.textContent).toContain(t("settings.language"));

    // Reset the module-level language so later tests in this file render zh.
    persistLanguagePreference("system");
  });

  it("reloads settings when another control surface announces a change", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => expect(view.getByDisplayValue("17890")).toBeInTheDocument());
    await waitFor(() => expect(listenStateChanged).toHaveBeenCalledOnce());

    getSettings.mockResolvedValueOnce({
      mixed_listen: "127.0.0.1",
      mixed_port: 18081,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: false,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      language: "system",
      check_app_updates: true,
      probe_exit_ip: true,
      tray_display_mode: "icon_and_speed",
      launch_at_login: false,
      tun: tunSettings,
    });

    act(() => stateChangedHandler?.());

    await waitFor(() => {
      expect(view.getByDisplayValue("18081")).toBeInTheDocument();
    });
  });

  it("preserves an unrelated remote change while a local save is pending", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => expect(view.getByDisplayValue("17890")).toBeInTheDocument());
    await waitFor(() => expect(listenStateChanged).toHaveBeenCalledOnce());

    let finishSave = () => {};
    saveSettings.mockReturnValueOnce(
      new Promise<void>((resolve) => {
        finishSave = resolve;
      }),
    );
    fireEvent.change(view.getByDisplayValue("17890"), {
      target: { value: "18080" },
    });
    await waitFor(
      () => expect(saveSettings).toHaveBeenCalledOnce(),
      { timeout: 2000 },
    );
    expect(saveSettings.mock.calls[0][0]).toEqual({ mixed_port: 18080 });

    getSettings.mockResolvedValueOnce({
      mixed_listen: "127.0.0.1",
      mixed_port: 18080,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: false,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      language: "en",
      check_app_updates: true,
      probe_exit_ip: true,
      tray_display_mode: "icon_and_speed",
      launch_at_login: false,
      tun: tunSettings,
    });
    act(() => stateChangedHandler?.());
    await act(async () => {
      finishSave();
    });

    await waitFor(() => {
      expect(view.getByDisplayValue("18080")).toBeInTheDocument();
      expect(view.getByRole("combobox", { name: t("settings.language") })).toHaveTextContent(
        LANGUAGE_LABELS.en,
      );
    });
  });

  it("keeps an invalid local draft when another control surface changes", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => expect(view.getByDisplayValue("17890")).toBeInTheDocument());
    await waitFor(() => expect(listenStateChanged).toHaveBeenCalledOnce());

    const port = view.getByDisplayValue("17890");
    fireEvent.change(port, { target: { value: "80" } });
    await waitFor(
      () => {
        expect(container.textContent).toContain("1024");
        expect(saveSettings).not.toHaveBeenCalled();
      },
      { timeout: 2000 },
    );
    const readsBeforeEvent = getSettings.mock.calls.length;

    getSettings.mockResolvedValueOnce({
      mixed_listen: "127.0.0.1",
      mixed_port: 18081,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: false,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      language: "en",
      check_app_updates: true,
      probe_exit_ip: true,
      tray_display_mode: "icon_and_speed",
      launch_at_login: false,
      tun: tunSettings,
    });

    act(() => stateChangedHandler?.());

    expect(view.getByDisplayValue("80")).toBeInTheDocument();
    expect(container.textContent).toContain("1024");
    expect(getSettings).toHaveBeenCalledTimes(readsBeforeEvent);
  });

  it("lets the settings panel fill the content pane", () => {
    const { container } = render(<Settings />);
    expect(within(container).getByTestId("settings-panel")).toBeInTheDocument();
    expect(within(container).getByTestId("settings-stack")).toBeInTheDocument();
  });

  it("ends the page with the GitHub link", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText(t("settings.openDataDir"))).toBeInTheDocument();
    });

    const footer = view.getByTestId("settings-footer");
    const stack = view.getByTestId("settings-stack");
    expect(stack.lastElementChild).toBe(footer);
    expect(footer).not.toHaveTextContent(APP_VERSION);

    fireEvent.click(
      within(footer as HTMLElement).getByRole("button", {
        name: t("settings.githubAria"),
      }),
    );
    expect(openProjectPage).toHaveBeenCalledTimes(1);
  });

  it("reports a failed GitHub link through the capsule", async () => {
    openProjectPage.mockRejectedValueOnce("no browser");
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByTestId("settings-footer")).toBeInTheDocument();
    });

    fireEvent.click(
      within(view.getByTestId("settings-footer")).getByRole("button", {
        name: t("settings.githubAria"),
      }),
    );
    await waitFor(() =>
      expect(view.getByTestId("capsule-toast")).toHaveTextContent("no browser"),
    );
  });

  it("auto-saves the TUN switch", async () => {
    getStatus.mockResolvedValue({
      ...defaultStatus,
      helper_installed: true,
    });
    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toBeInTheDocument();
    });
    expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
      "aria-checked",
      "false",
    );

    fireEvent.click(view.getByLabelText(t("settings.tunEnable")));
    expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
      "aria-checked",
      "true",
    );

    await waitFor(
      () => {
        expect(saveSettings).toHaveBeenCalledWith(
          expect.objectContaining({
            tun: expect.objectContaining({ enabled: true }),
          }),
        );
      },
      { timeout: 2000 },
    );
    expect(start).not.toHaveBeenCalled();
  });

  it("rolls the TUN switch back when saving the setting fails", async () => {
    saveSettings.mockRejectedValue("disk full");
    getStatus.mockResolvedValue({
      ...defaultStatus,
      helper_installed: true,
    });
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
        "aria-checked",
        "false",
      );
    });
    fireEvent.click(view.getByLabelText(t("settings.tunEnable")));
    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalled();
      expect(container.textContent).toContain("disk full");
    });
    expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
      "aria-checked",
      "false",
    );
  });

  it("refreshes shared status after persisting TUN so Home sees the new desire", async () => {
    getStatus.mockResolvedValue({
      ...defaultStatus,
      helper_installed: true,
    });
    const { container } = render(
      <RuntimeStoreProvider>
        <Settings />
      </RuntimeStoreProvider>,
    );
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toBeInTheDocument();
    });
    const statusCallsAfterLoad = getStatus.mock.calls.length;
    fireEvent.click(view.getByLabelText(t("settings.tunEnable")));
    await waitFor(() => {
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          tun: expect.objectContaining({ enabled: true }),
        }),
      );
    });
    await waitFor(() => {
      expect(getStatus.mock.calls.length).toBeGreaterThan(statusCallsAfterLoad);
    });
  });

  it("delegates turning TUN off while capture is live to the transactional save path", async () => {
    getStatus.mockResolvedValue({
      ...defaultStatus,
      helper_installed: true,
      configured_tun: true,
      traffic_capture: "tun",
      tun_status: "enabled",
      tun_interface: "utun42",
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: false,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      language: "system",
      check_app_updates: true,
      probe_exit_ip: true,
      tray_display_mode: "icon_and_speed",
      tun: { ...tunSettings, enabled: true },
    });

    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
        "aria-checked",
        "true",
      );
    });

    fireEvent.click(view.getByLabelText(t("settings.tunEnable")));
    expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
      "aria-checked",
      "false",
    );
    await waitFor(
      () => {
        expect(saveSettings).toHaveBeenCalledWith(
          expect.objectContaining({
            tun: expect.objectContaining({ enabled: false }),
          }),
        );
      },
      { timeout: 2000 },
    );
    expect(start).not.toHaveBeenCalled();
  });

  it("prompts helper install before enabling TUN when the helper is missing", async () => {
    installHelper.mockResolvedValue(undefined);
    // After the install action the status reports the helper as authorized.
    getStatus
      .mockResolvedValue({ ...defaultStatus, helper_installed: false })
      .mockResolvedValueOnce({ ...defaultStatus, helper_installed: false })
      .mockResolvedValueOnce({ ...defaultStatus, helper_installed: true });

    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toBeInTheDocument();
    });

    // First attempt: no helper -> dialog, switch stays off, nothing saved.
    fireEvent.click(view.getByLabelText(t("settings.tunEnable")));
    expect(screen.getByRole("alertdialog")).toBeInTheDocument();
    expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
      "aria-checked",
      "false",
    );
    expect(saveSettings).not.toHaveBeenCalled();

    // Cancel: dialog closes, switch stays off, nothing saved.
    fireEvent.click(screen.getByRole("button", { name: t("common.cancel") }));
    await waitFor(() => {
      expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
    });
    expect(saveSettings).not.toHaveBeenCalled();
    expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
      "aria-checked",
      "false",
    );

    // Second attempt: confirm -> install runs, then the TUN-on setting saves.
    fireEvent.click(view.getByLabelText(t("settings.tunEnable")));
    fireEvent.click(screen.getByRole("button", { name: t("tunDialog.installAndEnable") }));
    await waitFor(() => {
      expect(installHelper).toHaveBeenCalledTimes(1);
      expect(saveSettings).toHaveBeenCalledWith(
        expect.objectContaining({
          tun: expect.objectContaining({ enabled: true }),
        }),
      );
    });
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
        "aria-checked",
        "true",
      );
    });
  });

  it("enables TUN via the one-time scheduled-task elevation on a platform without a helper", async () => {
    // Windows (plan B): no install dialog, no UAC relaunch; the one-time
    // elevation component is installed and the TUN-on desire is saved for the
    // backend to apply. With the service off the proxy is not started here.
    ensureTunElevation.mockResolvedValue(undefined);
    getStatus.mockResolvedValue({
      ...defaultStatus,
      helper_supported: false,
      helper_installed: false,
      tun_elevation_ready: false,
    });

    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toBeInTheDocument();
    });

    fireEvent.click(view.getByLabelText(t("settings.tunEnable")));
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
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
        "aria-checked",
        "true",
      );
    });
  });

  it("skips the one-time elevation when the scheduled task is already ready", async () => {
    ensureTunElevation.mockResolvedValue(undefined);
    getStatus.mockResolvedValue({
      ...defaultStatus,
      helper_supported: false,
      helper_installed: false,
      tun_elevation_ready: true,
    });

    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toBeInTheDocument();
    });

    fireEvent.click(view.getByLabelText(t("settings.tunEnable")));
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

  it("reports a cancelled one-time elevation when enabling TUN", async () => {
    // Windows, setup prompt cancelled: nothing was persisted or started, the
    // error surfaces and the switch stays off.
    ensureTunElevation.mockRejectedValue("tun.elevation_cancelled: x");
    getStatus.mockResolvedValue({
      ...defaultStatus,
      helper_supported: false,
      helper_installed: false,
      tun_elevation_ready: false,
    });

    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toBeInTheDocument();
    });

    fireEvent.click(view.getByLabelText(t("settings.tunEnable")));
    await waitFor(() => {
      expect(container.textContent).toContain("tun.elevation_cancelled");
    });
    expect(saveSettings).not.toHaveBeenCalled();
    expect(start).not.toHaveBeenCalled();
    expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
      "aria-checked",
      "false",
    );
  });

  it("keeps TUN off when the guided helper install fails", async () => {
    installHelper.mockRejectedValue("tun.helper_install_failed: x");
    getStatus.mockResolvedValue({ ...defaultStatus, helper_installed: false });

    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toBeInTheDocument();
    });

    fireEvent.click(view.getByLabelText(t("settings.tunEnable")));
    fireEvent.click(screen.getByRole("button", { name: t("tunDialog.installAndEnable") }));

    await waitFor(() => {
      expect(container.textContent).toContain("tun.helper_install_failed");
    });
    expect(saveSettings).not.toHaveBeenCalled();
    expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
      "aria-checked",
      "false",
    );
  });

  it("rejects the guided install when the form has validation errors", async () => {
    installHelper.mockResolvedValue(undefined);
    // Install converges (poll sees the helper installed); the persistence
    // step then rejects the invalid form.
    getStatus
      .mockResolvedValue({ ...defaultStatus, helper_installed: false })
      .mockResolvedValueOnce({ ...defaultStatus, helper_installed: false })
      .mockResolvedValueOnce({ ...defaultStatus, helper_installed: true });

    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toBeInTheDocument();
    });

    // Make the form invalid, like the auto-save guard would block.
    fireEvent.change(view.getByDisplayValue("17890"), {
      target: { value: "80" },
    });
    await waitFor(() => {
      expect(container.textContent).toContain("1024");
      expect(saveSettings).not.toHaveBeenCalled();
    });

    fireEvent.click(view.getByLabelText(t("settings.tunEnable")));
    fireEvent.click(screen.getByRole("button", { name: t("tunDialog.installAndEnable") }));

    await waitFor(() => {
      expect(installHelper).toHaveBeenCalledTimes(1);
      expect(container.textContent).toContain(t("settings.tunNotSaved"));
    });
    // No TUN-on save, no success flash, switch stays off.
    expect(saveSettings).not.toHaveBeenCalled();
    expect(container.textContent).not.toContain(t("common.saved"));
    expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
      "aria-checked",
      "false",
    );
  });

  it("does not claim success when the helper state never converges", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      installHelper.mockResolvedValue(undefined);
      getStatus.mockResolvedValue({ ...defaultStatus, helper_installed: false });

      const { container } = render(<Settings />);
      const view = within(container);
      await waitFor(() => {
        expect(view.getByLabelText(t("settings.tunEnable"))).toBeInTheDocument();
      });

      fireEvent.click(view.getByLabelText(t("settings.tunEnable")));
      fireEvent.click(screen.getByRole("button", { name: t("tunDialog.installAndEnable") }));
      await waitFor(() => {
        expect(installHelper).toHaveBeenCalled();
      });

      // Let the status-poll window (8 x 400ms) exhaust.
      await act(async () => {
        await vi.advanceTimersByTimeAsync(4000);
      });

      expect(container.textContent).toContain(t("settings.helperStatusUnconfirmed"));
      expect(saveSettings).not.toHaveBeenCalled();
      expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
        "aria-checked",
        "false",
      );
    } finally {
      vi.useRealTimers();
    }
  });

  it("disables the TUN switch and shows the reason when unavailable", async () => {
    getStatus.mockResolvedValue({
      ...defaultStatus,
      tun_available: false,
      tun_unavailable_reason: { key: "tun.unsupportedPlatform" },
    });

    const { container } = render(<Settings />);
    const view = within(container);

    // Wait for the status payload to render: the switch is also disabled
    // before the first status arrives (`!loaded`), so asserting the disabled
    // state alone would race with the mocked status resolution.
    await waitFor(() => {
      expect(container.textContent).toContain(t("tun.unsupportedPlatform"));
    });
    expect(view.getByLabelText(t("settings.tunEnable"))).toBeDisabled();
  });

  it("hides the TUN card entirely when the platform hides TUN UI", async () => {
    getStatus.mockResolvedValue({
      ...defaultStatus,
      tun_available: false,
      tun_unavailable_reason: { key: "tun.unsupportedPlatform" },
      tun_ui_hidden: true,
    });

    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("combobox", { name: t("settings.theme") })).toBeInTheDocument();
    });
    expect(view.queryByText(t("settings.tun"))).not.toBeInTheDocument();
    expect(
      view.queryByLabelText(t("settings.tunEnable")),
    ).not.toBeInTheDocument();
    expect(
      view.queryByRole("button", { name: t("settings.installHelper") }),
    ).not.toBeInTheDocument();
    expect(container.textContent).not.toContain(t("tun.unsupportedPlatform"));
  });

  it("disables the TUN switch while a TUN transition is in progress", async () => {
    getStatus.mockResolvedValue({
      ...defaultStatus,
      configured_tun: true,
      tun_status: "preparing",
    });

    const { container } = render(<Settings />);
    const view = within(container);

    // The switch is disabled before the first status arrives (`!loaded`);
    // wait for the transition hint to render first.
    await waitFor(() => {
      expect(container.textContent).toContain(t("settings.tunTransition.preparing"));
    });
    expect(view.getByLabelText(t("settings.tunEnable"))).toBeDisabled();
  });

  it("follows runtime-store TUN transitions after the initial load", async () => {
    let onCore = () => {};
    listenCoreStatusChanged.mockImplementation((handler: () => void) => {
      onCore = handler;
      return Promise.resolve(() => {});
    });
    getStatus.mockResolvedValue({
      ...defaultStatus,
      configured_tun: true,
      tun_status: "disabled",
    });

    const { container } = render(
      <RuntimeStoreProvider>
        <Settings />
      </RuntimeStoreProvider>,
    );
    const view = within(container);

    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toBeEnabled();
    });
    await waitFor(() => {
      expect(listenCoreStatusChanged).toHaveBeenCalled();
    });

    getStatus.mockResolvedValue({
      ...defaultStatus,
      configured_tun: true,
      tun_status: "preparing",
    });
    await act(async () => {
      onCore();
    });
    await waitFor(() => {
      expect(container.textContent).toContain(t("settings.tunTransition.preparing"));
    });
    expect(view.getByLabelText(t("settings.tunEnable"))).toBeDisabled();
  });

  it("shows the active TUN interface and transition hint when capture is live", async () => {
    getStatus.mockResolvedValue({
      ...defaultStatus,
      configured_tun: true,
      traffic_capture: "tun",
      tun_status: "enabled",
      tun_interface: "utun42",
    });
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: false,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: { ...tunSettings, enabled: true },
    });

    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() => {
      expect(container.textContent).toContain(t("common.withIface", { iface: "utun42" }));
    });
    expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
      "aria-checked",
      "true",
    );
  });

  it("disables install and enables uninstall when the helper is installed", async () => {
    getStatus.mockResolvedValue({ ...defaultStatus, helper_installed: true });

    const { container } = render(<Settings />);
    const view = within(container);

    // The install button is also disabled before the first status arrives
    // (`!loaded`); wait for the installed state to enable uninstall.
    await waitFor(() => {
      expect(
        view.getByRole("button", { name: t("settings.uninstallHelper") }),
      ).not.toBeDisabled();
    });
    expect(view.getByRole("button", { name: t("settings.installHelper") })).toBeDisabled();
  });

  it("enables install and disables uninstall when the helper is missing", async () => {
    getStatus.mockResolvedValue({ ...defaultStatus, helper_installed: false });

    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("button", { name: t("settings.installHelper") })).not.toBeDisabled();
    });
    expect(view.getByRole("button", { name: t("settings.uninstallHelper") })).toBeDisabled();
  });

  it("blocks TUN and offers an update when the helper core is stale", async () => {
    installHelper.mockResolvedValue(undefined);
    getStatus.mockResolvedValue({
      ...defaultStatus,
      helper_installed: true,
      helper_stale: true,
    });

    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("button", { name: t("settings.updateHelper") })).toBeInTheDocument();
    });
    expect(container.textContent).toContain(t("settings.helperStale"));
    expect(view.getByLabelText(t("settings.tunEnable"))).toBeDisabled();

    fireEvent.click(view.getByRole("button", { name: t("settings.updateHelper") }));
    await waitFor(() => {
      expect(installHelper).toHaveBeenCalled();
    });
  });

  it("disables helper update/uninstall while TUN capture is active", async () => {
    getStatus.mockResolvedValue({
      ...defaultStatus,
      helper_installed: true,
      helper_stale: true,
      configured_tun: true,
      traffic_capture: "tun",
      tun_status: "enabled",
    });

    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("button", { name: t("settings.updateHelper") })).toBeDisabled();
    });
    expect(view.getByRole("button", { name: t("settings.uninstallHelper") })).toBeDisabled();
    expect(container.textContent).toContain(
      t("settings.tunActiveWithIface", { interface: "" }),
    );
  });

  it("installs and uninstalls the helper through the authorization dialog", async () => {
    installHelper.mockResolvedValue(undefined);
    uninstallHelper.mockResolvedValue(undefined);
    // Call order: initial load (false) -> after install action (true) ->
    // after uninstall action (false, base). The Once queue is consumed
    // first-in-first-out, so both states are queued explicitly.
    getStatus
      .mockResolvedValue({ ...defaultStatus, helper_installed: false })
      .mockResolvedValueOnce({ ...defaultStatus, helper_installed: false })
      .mockResolvedValueOnce({ ...defaultStatus, helper_installed: true });

    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("button", { name: t("settings.installHelper") })).toBeInTheDocument();
    });

    fireEvent.click(view.getByRole("button", { name: t("settings.installHelper") }));
    await waitFor(() => {
      expect(installHelper).toHaveBeenCalled();
      expect(view.getByRole("button", { name: t("settings.uninstallHelper") })).not.toBeDisabled();
    });

    fireEvent.click(view.getByRole("button", { name: t("settings.uninstallHelper") }));
    await waitFor(() => {
      expect(uninstallHelper).toHaveBeenCalled();
    });
    expect(container.textContent).not.toContain(t("error.tun.helper_install_failed"));
  });

  it("turns the TUN setting off when the helper is uninstalled while TUN is enabled", async () => {
    uninstallHelper.mockResolvedValue(undefined);
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: false,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      tun: { ...tunSettings, enabled: true },
    });
    // Initial load reports the helper installed; after the uninstall action
    // it reports the helper gone.
    getStatus
      .mockResolvedValue({ ...defaultStatus, helper_installed: true })
      .mockResolvedValueOnce({ ...defaultStatus, helper_installed: true })
      .mockResolvedValueOnce({ ...defaultStatus, helper_installed: false });

    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
        "aria-checked",
        "true",
      );
    });

    fireEvent.click(view.getByRole("button", { name: t("settings.uninstallHelper") }));
    await waitFor(() => {
      expect(uninstallHelper).toHaveBeenCalled();
    });
    await waitFor(
      () => {
        expect(saveSettings).toHaveBeenCalledWith(
          expect.objectContaining({
            tun: expect.objectContaining({ enabled: false }),
          }),
        );
      },
      { timeout: 2000 },
    );
    expect(view.getByLabelText(t("settings.tunEnable"))).toHaveAttribute(
      "aria-checked",
      "false",
    );
  });

  it("surfaces a helper install failure without claiming success", async () => {
    installHelper.mockRejectedValue("tun.helper_install_failed: x");

    const { container } = render(<Settings />);
    const view = within(container);

    await waitFor(() => {
      expect(view.getByRole("button", { name: t("settings.installHelper") })).toBeInTheDocument();
    });
    fireEvent.click(view.getByRole("button", { name: t("settings.installHelper") }));

    await waitFor(() => {
      expect(container.textContent).toContain("tun.helper_install_failed");
    });
  });

  it("checks for app updates from the settings card", async () => {
    checkAppUpdate.mockResolvedValue({
      available: true,
      version: "0.1.6",
      notes: "fixes",
      skipped: false,
      should_prompt: false,
    });
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByRole("button", { name: t("settings.updateCheck") })).toBeEnabled();
    });
    fireEvent.click(view.getByRole("button", { name: t("settings.updateCheck") }));
    await waitFor(() => {
      expect(checkAppUpdate).toHaveBeenCalledWith(false);
      expect(container.textContent).toContain(t("settings.updateAvailable", { version: "0.1.6" }));
    });
    expect(view.getByRole("button", { name: t("settings.updateInstall") })).toBeInTheDocument();
    fireEvent.click(view.getByRole("button", { name: t("settings.updateInstall") }));
    await waitFor(() => {
      expect(installAppUpdate).toHaveBeenCalled();
    });
  });

  it("still offers install after a check that marks the version skipped", async () => {
    checkAppUpdate.mockResolvedValue({
      available: true,
      version: "0.1.6",
      notes: null,
      skipped: true,
      should_prompt: false,
    });
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByRole("button", { name: t("settings.updateCheck") })).toBeEnabled();
    });
    fireEvent.click(view.getByRole("button", { name: t("settings.updateCheck") }));
    await waitFor(() => {
      expect(container.textContent).toContain(t("settings.updateAvailable", { version: "0.1.6" }));
    });
    expect(view.getByRole("button", { name: t("settings.updateInstall") })).toBeInTheDocument();
  });

  it("shows install next to check when a parent reported an available update", async () => {
    const { container } = render(
      <Settings
        availableUpdate={{
          available: true,
          version: "0.1.6",
          notes: "fixes",
          skipped: false,
          should_prompt: false,
        }}
      />,
    );
    const view = within(container);
    await waitFor(() => {
      expect(view.getByRole("button", { name: t("settings.updateCheck") })).toBeEnabled();
    });
    expect(container.textContent).toContain(t("settings.updateAvailable", { version: "0.1.6" }));
    expect(view.getByRole("button", { name: t("settings.updateInstall") })).toBeInTheDocument();
  });

  it("explains a missing GitHub update catalog from a structured IPC payload", async () => {
    checkAppUpdate.mockRejectedValue({
      code: "update.feed_unavailable",
      message: "Could not fetch a valid release JSON from the remote",
    });
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByRole("button", { name: t("settings.updateCheck") })).toBeEnabled();
    });
    fireEvent.click(view.getByRole("button", { name: t("settings.updateCheck") }));
    await waitFor(() => {
      expect(container.textContent).toContain(t("settings.updateFeedUnavailable"));
    });
    expect(container.textContent).not.toContain(t("settings.updateCheckFailed"));
    expect(container.textContent).not.toContain("[object Object]");
  });

  it("explains a missing GitHub update catalog instead of blaming the proxy", async () => {
    checkAppUpdate.mockRejectedValue(
      "update.feed_unavailable: Could not fetch a valid release JSON from the remote",
    );
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByRole("button", { name: t("settings.updateCheck") })).toBeEnabled();
    });
    fireEvent.click(view.getByRole("button", { name: t("settings.updateCheck") }));
    await waitFor(() => {
      expect(container.textContent).toContain(t("settings.updateFeedUnavailable"));
    });
    expect(container.textContent).not.toContain(t("settings.updateCheckFailed"));
  });

  it("does not treat a mention of an update code as the error code", async () => {
    checkAppUpdate.mockRejectedValue(
      "network error (docs mention update.feed_unavailable)",
    );
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByRole("button", { name: t("settings.updateCheck") })).toBeEnabled();
    });
    fireEvent.click(view.getByRole("button", { name: t("settings.updateCheck") }));
    await waitFor(() => {
      expect(container.textContent).toContain("network error");
    });
    expect(container.textContent).not.toContain(t("settings.updateFeedUnavailable"));
  });

  it("keeps the proxy hint for a real update check network failure", async () => {
    checkAppUpdate.mockRejectedValue(
      "update.check_failed: error sending request for url",
    );
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByRole("button", { name: t("settings.updateCheck") })).toBeEnabled();
    });
    fireEvent.click(view.getByRole("button", { name: t("settings.updateCheck") }));
    await waitFor(() => {
      expect(container.textContent).toContain(t("settings.updateCheckFailed"));
    });
  });

  it("persists turning off automatic update checks", async () => {
    const { container } = render(<Settings />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.updateAutoCheck"))).toBeInTheDocument();
    });
    fireEvent.click(view.getByLabelText(t("settings.updateAutoCheck")));
    await waitFor(
      () => {
        expect(saveSettings).toHaveBeenCalledWith(
          expect.objectContaining({ check_app_updates: false }),
        );
      },
      { timeout: 2000 },
    );
  });

  it("clears the sidebar upgrade when automatic checks are turned off", async () => {
    const onAvailableUpdate = vi.fn();
    const available = {
      available: true,
      version: "0.1.6",
      notes: "fixes",
      skipped: false,
      should_prompt: false,
    };
    const { container } = render(
      <Settings
        availableUpdate={available}
        onAvailableUpdate={onAvailableUpdate}
      />,
    );
    const view = within(container);
    await waitFor(() => {
      expect(view.getByLabelText(t("settings.updateAutoCheck"))).toBeInTheDocument();
    });
    expect(view.getByRole("button", { name: t("settings.updateInstall") })).toBeInTheDocument();
    fireEvent.click(view.getByLabelText(t("settings.updateAutoCheck")));
    expect(onAvailableUpdate).toHaveBeenCalledWith(null);
    expect(view.getByRole("button", { name: t("settings.updateInstall") })).toBeInTheDocument();
    expect(container.textContent).toContain(t("settings.updateAvailable", { version: "0.1.6" }));
    fireEvent.click(view.getByLabelText(t("settings.updateAutoCheck")));
    expect(onAvailableUpdate).toHaveBeenLastCalledWith(available);
  });

  it("does not restore the sidebar after a manual check while auto-check is off", async () => {
    getSettings.mockResolvedValue({
      mixed_listen: "127.0.0.1",
      mixed_port: 17890,
      clash_api_listen: "127.0.0.1",
      clash_api_port: 19090,
      selected_tag: null,
      auto_set_system_proxy: false,
      proxy_service_enabled: false,
      allow_lan: false,
      proxy_mode: "rule",
      language: "system",
      check_app_updates: false,
      probe_exit_ip: true,
      tray_display_mode: "icon_and_speed",
      tun: tunSettings,
    });
    checkAppUpdate.mockResolvedValue({
      available: true,
      version: "0.1.6",
      notes: "fixes",
      skipped: false,
      should_prompt: false,
    });
    const onAvailableUpdate = vi.fn();
    const { container } = render(
      <Settings onAvailableUpdate={onAvailableUpdate} />,
    );
    const view = within(container);
    await waitFor(() => {
      expect(view.getByRole("button", { name: t("settings.updateCheck") })).toBeEnabled();
    });
    fireEvent.click(view.getByRole("button", { name: t("settings.updateCheck") }));
    await waitFor(() => {
      expect(container.textContent).toContain(t("settings.updateAvailable", { version: "0.1.6" }));
    });
    expect(onAvailableUpdate).toHaveBeenCalledWith(null);
    expect(view.getByRole("button", { name: t("settings.updateInstall") })).toBeInTheDocument();
  });

  it("disables the TUN switch while a live TUN toggle is in flight", async () => {
    let resolveSave: (() => void) | null = null;
    saveSettings.mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          resolveSave = resolve;
        }),
    );
    getStatus.mockResolvedValue({
      ...defaultStatus,
      helper_installed: true,
    });

    const { container } = render(<Settings />);
    const view = within(container);
    const toggle = await waitFor(() => {
      const el = view.getByLabelText(t("settings.tunEnable"));
      expect(el).toBeEnabled();
      return el;
    });

    fireEvent.click(toggle);
    await waitFor(() => {
      expect(toggle).toBeDisabled();
    });
    fireEvent.click(toggle);
    expect(saveSettings).toHaveBeenCalledTimes(1);

    await act(async () => {
      resolveSave?.();
    });
    await waitFor(() => {
      expect(toggle).toBeEnabled();
    });
  });
});
