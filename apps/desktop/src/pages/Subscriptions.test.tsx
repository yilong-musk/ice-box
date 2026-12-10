// SPDX-License-Identifier: GPL-3.0-or-later

import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { formatLocale, t } from "../lib/i18n";
import {
  autoUpdateNeverLabel,
  intervalLabel,
} from "../lib/subscriptionAutoUpdate";
import { openSelectList, pickSelectOption } from "@/test/pickSelect";
import { api } from "../api/client";
import { clearNodesSnapshot } from "../lib/nodes";
import {
  readSubscriptionsSnapshot,
  writeSubscriptionsSnapshot,
} from "../lib/pageSnapshots";
import {
  installTitlebarActionsSlot,
  removeTitlebarActionsSlot,
} from "../test/titlebar";
import { Subscriptions } from "./Subscriptions";

const phoneShell = vi.hoisted(() => ({ value: false }));
const decodeQr = vi.hoisted(() => vi.fn((): { data: string } | null => null));

vi.mock("jsqr", () => ({ default: decodeQr }));

vi.mock("@platform/shell", () => ({
  isPhoneShell: () => phoneShell.value,
}));

const listSubscriptions = vi.fn();
const removeSubscription = vi.fn();
const listenStateChanged = vi.fn();
const copySubscriptionShare = vi.fn();
const exportSubscriptionSingbox = vi.fn();

vi.mock("../lib/nodes", () => ({
  clearNodesSnapshot: vi.fn(),
}));

vi.mock("../api/client", async () => {
  const format = await import("../api/format");
  return {
    ...format,
    api: {
      listSubscriptions: (...args: unknown[]) => listSubscriptions(...args),
      addSubscription: vi.fn(),
      importSubscriptionFile: vi.fn(),
      updateSubscription: vi.fn(),
      setSubscriptionActive: vi.fn(),
      setSubscriptionAutoUpdate: vi.fn(),
      removeSubscription: (...args: unknown[]) => removeSubscription(...args),
      listenStateChanged: (...args: unknown[]) => listenStateChanged(...args),
      copySubscriptionShare: (...args: unknown[]) =>
        copySubscriptionShare(...args),
      exportSubscriptionSingbox: (...args: unknown[]) =>
        exportSubscriptionSingbox(...args),
    },
  };
});

/** Handler the page registers for `app://state-changed` (tray actions). */
let stateChangedHandler: (() => void) | null = null;

function sampleMeta(overrides: Partial<Record<string, unknown>> = {}) {
  return {
    id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
    name: "sub-a",
    url: "https://example.com/a",
    active: true,
    format: "singbox",
    node_count: 1,
    group_count: 0,
    rule_count: 0,
    has_dns: false,
    parse_warnings: [],
    last_updated: null,
    last_error: null,
    etag: null,
    last_modified: null,
    userinfo: null,
    provider_info: [],
    auto_update: false,
    auto_update_interval: null,
    ...overrides,
  };
}

describe("Subscriptions", () => {
  beforeEach(() => {
    installTitlebarActionsSlot();
    phoneShell.value = false;
    vi.clearAllMocks();
    stateChangedHandler = null;
    listenStateChanged.mockImplementation((handler: () => void) => {
      stateChangedHandler = handler;
      return Promise.resolve(() => {});
    });
    listSubscriptions.mockResolvedValue([]);
    vi.mocked(clearNodesSnapshot).mockClear();
  });

  afterEach(() => {
    removeTitlebarActionsSlot();
    vi.unstubAllGlobals();
  });

  it("shows a loading line, not the empty state, before the first read lands", () => {
    listSubscriptions.mockReturnValue(new Promise(() => {}));
    const view = within(render(<Subscriptions />).container);
    expect(view.getByText(t("subs.loading"))).toBeInTheDocument();
    expect(view.queryByText(t("subs.emptyTitle"))).toBeNull();
  });

  it("opens on the last list read this session while it reads the current one", async () => {
    writeSubscriptionsSnapshot([sampleMeta({ name: "cached-sub" })]);
    listSubscriptions.mockReturnValue(new Promise(() => {}));
    const view = within(render(<Subscriptions />).container);
    expect(view.getByText("cached-sub")).toBeInTheDocument();
    expect(view.queryByText(t("subs.loading"))).toBeNull();
    await waitFor(() => expect(listSubscriptions).toHaveBeenCalledTimes(1));
  });

  it("keeps the list it read for the next mount", async () => {
    listSubscriptions.mockResolvedValue([sampleMeta({ name: "fresh-sub" })]);
    const view = within(render(<Subscriptions />).container);
    await view.findByText("fresh-sub");
    expect(readSubscriptionsSnapshot()?.map((s) => s.name)).toEqual(["fresh-sub"]);
  });

  it("hides subscription auto-update on the phone", async () => {
    phoneShell.value = true;
    listSubscriptions.mockResolvedValue([
      sampleMeta({ name: "a", auto_update: true }),
    ]);
    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("a")).toBeInTheDocument();
    });
    expect(view.queryByRole("combobox", { name: t("subs.autoUpdate") })).not.toBeInTheDocument();
  });

  it("opens the import dialog from the subscription list", async () => {
    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: t("subs.importTitle") })).toBeInTheDocument();
    });
    expect(view.queryByPlaceholderText(t("subs.urlPlaceholder"))).not.toBeInTheDocument();
    expect(view.getByText(t("subs.emptyTitle"))).toBeInTheDocument();
    expect(view.getByText(t("subs.emptyDesc"))).toBeInTheDocument();
    expect(container.querySelector(".sub-list")).toBeNull();
    expect(view.getByTestId("subs-panel")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: t("subs.importTitle") }));
    const dialog = await screen.findByRole("dialog");
    expect(
      within(dialog).getByPlaceholderText(t("subs.urlPlaceholder")),
    ).toBeInTheDocument();
    expect(
      within(dialog).getByRole("button", { name: t("subs.importFromFile") }),
    ).toBeInTheDocument();
    expect(
      within(dialog).queryByRole("button", { name: t("subs.importFromQr") }),
    ).not.toBeInTheDocument();
  });

  it("re-reads the active subscription after a tray switch", async () => {
    const secondId = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff";
    listSubscriptions.mockResolvedValue([
      sampleMeta({ name: "sub-a", active: true }),
      sampleMeta({ id: secondId, name: "sub-b", active: false }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });
    vi.mocked(clearNodesSnapshot).mockClear();
    const fetchesBefore = listSubscriptions.mock.calls.length;

    // The tray Subscriptions submenu made sub-b the active one.
    listSubscriptions.mockResolvedValue([
      sampleMeta({ name: "sub-a", active: false }),
      sampleMeta({ id: secondId, name: "sub-b", active: true }),
    ]);

    await act(async () => {
      stateChangedHandler?.();
    });

    await waitFor(() => {
      expect(listSubscriptions.mock.calls.length).toBeGreaterThan(fetchesBefore);
      const row = view.getByText("sub-b").closest("[data-slot=item]");
      expect(row).toHaveClass("border-primary");
    });
    expect(clearNodesSnapshot).toHaveBeenCalled();
  });

  it("draws each subscription as its own outlined row", async () => {
    const secondId = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff";
    listSubscriptions.mockResolvedValue([
      sampleMeta({ name: "sub-a", active: true }),
      sampleMeta({ id: secondId, name: "sub-b", active: false }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-b")).toBeInTheDocument();
    });

    const list = view.getByRole("list", { name: t("subs.listAria") });
    expect(list).toHaveClass("gap-3", "pb-14");
    expect(list.querySelector("[data-slot=item-separator]")).toBeNull();

    const rows = list.querySelectorAll("[data-slot=item]");
    expect(rows).toHaveLength(2);
    expect(rows[0]).toHaveAttribute("data-variant", "outline");
    expect(rows[0]).toHaveClass("bg-muted", "border-primary");
    expect(rows[0]).not.toHaveClass("border-border");
    expect(rows[1]).toHaveAttribute("data-variant", "outline");
    expect(rows[1]).toHaveClass("bg-muted", "border-border");
    expect(rows[1]).not.toHaveClass("border-primary");
  });

  it("does not drop the node snapshot when a tray event did not switch subscriptions", async () => {
    listSubscriptions.mockResolvedValue([
      sampleMeta({ name: "sub-a", active: true }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });
    vi.mocked(clearNodesSnapshot).mockClear();
    const fetchesBefore = listSubscriptions.mock.calls.length;

    await act(async () => {
      stateChangedHandler?.();
    });

    await waitFor(() => {
      expect(listSubscriptions.mock.calls.length).toBeGreaterThan(fetchesBefore);
    });
    expect(clearNodesSnapshot).not.toHaveBeenCalled();
  });

  it("renders share, update, and delete as icon buttons", async () => {
    listSubscriptions.mockResolvedValue([sampleMeta()]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });

    for (const label of [t("subs.share"), t("common.update"), t("common.delete")]) {
      const button = view.getByRole("button", { name: label });
      expect(button.querySelector("svg")).toBeInTheDocument();
      expect(button).not.toHaveTextContent(label);
      expect(button).toHaveAttribute("title", label);
    }
  });

  it("shows Updating on the row update button while updating", async () => {
    listSubscriptions.mockResolvedValue([sampleMeta()]);
    let resolveUpdate: () => void = () => {};
    vi.mocked(api.updateSubscription).mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveUpdate = () => resolve(sampleMeta());
        }),
    );

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });

    view.getByRole("button", { name: t("common.update") }).click();

    await waitFor(() => {
      expect(view.getByRole("button", { name: t("common.updating") })).toBeDisabled();
    });

    resolveUpdate();
    await waitFor(() => {
      expect(view.getByRole("button", { name: t("common.update") })).toBeEnabled();
    });
  });

  it("shows the updating label only on the clicked subscription row", async () => {
    const otherId = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff";
    listSubscriptions.mockResolvedValue([
      sampleMeta({ name: "sub-a", active: false }),
      sampleMeta({ id: otherId, name: "sub-b", active: false }),
    ]);
    let resolveUpdate: () => void = () => {};
    vi.mocked(api.updateSubscription).mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveUpdate = () => resolve(sampleMeta());
        }),
    );

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
      expect(view.getByText("sub-b")).toBeInTheDocument();
    });
    const rowA = view.getByText("sub-a").closest("[data-slot=item]") as HTMLElement;
    const rowB = view.getByText("sub-b").closest("[data-slot=item]") as HTMLElement;

    within(rowA).getByRole("button", { name: t("common.update") }).click();

    await waitFor(() => {
      expect(
        within(rowA).getByRole("button", { name: t("common.updating") }),
      ).toBeDisabled();
    });
    expect(
      within(rowB).getByRole("button", { name: t("common.update") }),
    ).toBeInTheDocument();

    resolveUpdate();
    await waitFor(() => {
      expect(
        within(rowA).getByRole("button", { name: t("common.update") }),
      ).toBeEnabled();
    });
  });

  it("shows a capsule toast after a successful manual update", async () => {
    listSubscriptions.mockResolvedValue([sampleMeta()]);
    vi.mocked(api.updateSubscription).mockResolvedValue(sampleMeta());

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });

    view.getByRole("button", { name: t("common.update") }).click();

    await waitFor(() => {
      expect(view.getByTestId("success-toast")).toHaveTextContent(
        t("subs.updated"),
      );
    });
    expect(view.queryByTestId("error-toast")).toBeNull();
  });

  it("keeps the success capsule off when a manual update fails", async () => {
    listSubscriptions.mockResolvedValue([sampleMeta()]);
    vi.mocked(api.updateSubscription).mockRejectedValueOnce(
      new Error("fetch failed"),
    );

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });

    view.getByRole("button", { name: t("common.update") }).click();

    await waitFor(() => {
      expect(view.getByTestId("error-toast")).toHaveTextContent("fetch failed");
    });
    await waitFor(() => {
      expect(
        view.getByRole("button", { name: t("common.update") }),
      ).toBeEnabled();
    });
    expect(view.queryByTestId("success-toast")).toBeNull();
  });

  it("shows only the error title when a manual update fails", async () => {
    listSubscriptions.mockResolvedValue([sampleMeta()]);
    vi.mocked(api.updateSubscription).mockRejectedValueOnce({
      code: "sub.fetch_failed",
      message: "fetch failed: certificate unknown issuer",
    });

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });

    view.getByRole("button", { name: t("common.update") }).click();

    await waitFor(() => {
      const toast = view.getByTestId("error-toast");
      expect(toast).toHaveTextContent(t("error.sub.fetch_failed"));
      expect(toast).not.toHaveTextContent("(sub.fetch_failed)");
      expect(toast).not.toHaveTextContent("certificate unknown issuer");
    });
  });

  it("keeps the success capsule off when an update reports an apply warning", async () => {
    listSubscriptions.mockResolvedValue([sampleMeta()]);
    const updateResult = {
      ...sampleMeta(),
      apply_warning: {
        code: "proxy.restore_failed",
        message: "core reloaded but system proxy was not restored",
      },
    };
    vi.mocked(api.updateSubscription).mockResolvedValue(updateResult);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });

    view.getByRole("button", { name: t("common.update") }).click();

    await waitFor(() => {
      expect(
        view.getByText(t("error.proxy.restore_failed"), { exact: false }),
      ).toBeInTheDocument();
    });
    await waitFor(() => {
      expect(
        view.getByRole("button", { name: t("common.update") }),
      ).toBeEnabled();
    });
    expect(view.queryByTestId("success-toast")).toBeNull();
  });

  it("keeps the success capsule off when the post-update reload fails", async () => {
    listSubscriptions.mockResolvedValueOnce([sampleMeta()]);
    vi.mocked(api.updateSubscription).mockResolvedValue(sampleMeta());
    listSubscriptions.mockRejectedValue(new Error("list failed"));

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });

    view.getByRole("button", { name: t("common.update") }).click();

    await waitFor(() => {
      expect(view.getByTestId("error-toast")).toHaveTextContent("list failed");
    });
    await waitFor(() => {
      expect(
        view.getByRole("button", { name: t("common.update") }),
      ).toBeEnabled();
    });
    expect(view.queryByTestId("success-toast")).toBeNull();
  });

  it("keeps the action error when the follow-up reload also fails", async () => {
    listSubscriptions.mockResolvedValueOnce([sampleMeta()]);
    vi.mocked(api.updateSubscription).mockRejectedValueOnce(
      new Error("update failed"),
    );
    listSubscriptions.mockRejectedValue(new Error("list failed"));

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });

    view.getByRole("button", { name: t("common.update") }).click();

    await waitFor(() => {
      expect(view.getByTestId("error-toast")).toHaveTextContent("update failed");
      expect(view.getByText("list failed")).toBeInTheDocument();
    });
    expect(view.queryByTestId("success-toast")).toBeNull();
  });

  it("shows an apply warning from a remove response", async () => {
    listSubscriptions.mockResolvedValue([sampleMeta({ name: "only-one" })]);
    removeSubscription.mockResolvedValue({
      ok: true,
      apply_warning: {
        code: "proxy.restore_failed",
        message: "core reloaded but system proxy was not restored",
      },
    });

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("only-one")).toBeInTheDocument();
    });

    fireEvent.click(view.getByRole("button", { name: t("common.delete") }));

    await waitFor(() => {
      expect(screen.getByRole("alertdialog")).toBeInTheDocument();
    });
    fireEvent.click(
      within(screen.getByRole("alertdialog")).getByRole("button", {
      name: t("common.delete"),
      }),
    );

    await waitFor(() => {
      expect(removeSubscription).toHaveBeenCalled();
      expect(view.getByText(t("error.proxy.restore_failed"), { exact: false })).toBeInTheDocument();
    });
  });

  it("shows only the update time, not format or profile stats", async () => {
    const updated = "2026-11-13T01:28:47.000Z";
    listSubscriptions.mockResolvedValue([
      sampleMeta({
        name: "flower",
        format: "sing_box",
        node_count: 44,
        group_count: 2,
        rule_count: 3,
        has_dns: true,
        last_updated: updated,
        parse_warnings: [
          { key: "parse.groupUnknownMember", params: { name: "x", member: "y" } },
        ],
      }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("flower")).toBeInTheDocument();
    });
    const expected = new Date(updated).toLocaleString(formatLocale());
    const line = view.getByText(expected);
    const title = line.closest("[data-slot=item-title]");
    expect(title).not.toBeNull();
    expect(title).toContainElement(view.getByText("flower"));
    expect(line.closest("[data-slot=item-description]")).toBeNull();
    expect(line).toHaveTextContent(expected);
    // The removed summary line printed the format and the profile stats. The
    // suite renders English, so check the strings the row would actually show.
    const row = view.getByText("flower").closest("[data-slot=item]");
    expect(row).not.toBeNull();
    for (const gone of ["sing_box", "44 nodes", "2 groups", "3 rules", "DNS"]) {
      expect(row?.textContent ?? "").not.toContain(gone);
    }
    expect(
      view.getByText(t("parse.groupUnknownMember", { name: "x", member: "y" }), {
        exact: false,
      }),
    ).toBeInTheDocument();
  });

  it("keeps the update time on its own line on the phone", async () => {
    phoneShell.value = true;
    const updated = "2026-11-13T01:28:47.000Z";
    listSubscriptions.mockResolvedValue([
      sampleMeta({
        name: "flower",
        last_updated: updated,
        provider_info: ["Traffic: 10 GB | 100 GB", "Expire: 2099-01-01"],
        provider_lines: [
          { text: "Traffic: 10 GB | 100 GB", role: "quota", long_term: false },
          { text: "Expire: 2099-01-01", role: "expiry", long_term: false },
        ],
      }),
    ]);

    const view = within(render(<Subscriptions />).container);
    await waitFor(() => {
      expect(view.getByText("flower")).toBeInTheDocument();
    });
    const expected = new Date(updated).toLocaleString(formatLocale());
    const time = view.getByText(expected);
    const title = view.getByText("flower").closest("[data-slot=item-title]");
    const traffic = view.getByTestId(`sub-traffic-${sampleMeta().id}`);
    expect(title).not.toContainElement(time);
    expect(time).toHaveAttribute("data-slot", "item-description");
    expect(traffic).not.toBe(time);
    const row = view.getByText("flower").closest("[data-slot=item]");
    expect(row?.querySelectorAll("[data-slot=item-description]")).toHaveLength(2);
  });

  it("shows a capsule toast when listing fails", async () => {
    listSubscriptions.mockRejectedValue(new Error("boom"));

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(listSubscriptions).toHaveBeenCalled();
    });
    expect(view.getByTestId("error-toast")).toHaveTextContent("boom");
  });

  it("keeps a persistent load error with a retry action", async () => {
    listSubscriptions.mockRejectedValueOnce(new Error("boom"));

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText(t("subs.loadFailedTitle"))).toBeInTheDocument();
    });
    expect(view.getAllByText("boom").length).toBeGreaterThan(0);
    expect(view.queryByText(t("subs.emptyTitle"))).not.toBeInTheDocument();

    listSubscriptions.mockResolvedValue([sampleMeta({ name: "a" })]);
    fireEvent.click(view.getByRole("button", { name: t("common.retry") }));

    await waitFor(() => {
      expect(view.getByText("a")).toBeInTheDocument();
    });
    expect(view.queryByText(t("subs.loadFailedTitle"))).not.toBeInTheDocument();
  });

  it("shows a capsule toast when activating a subscription fails", async () => {
    listSubscriptions.mockResolvedValue([sampleMeta({ name: "a", active: false })]);
    vi.mocked(api.setSubscriptionActive).mockRejectedValueOnce(
      new Error("activate failed"),
    );

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("a")).toBeInTheDocument();
    });
    fireEvent.click(view.getByText("a").closest("[data-slot=item]") as HTMLElement);

    await waitFor(() => {
      expect(view.getByTestId("error-toast")).toHaveTextContent(
        "activate failed",
      );
    });
  });

  it("shows a capsule toast when removing a subscription fails", async () => {
    listSubscriptions.mockResolvedValue([sampleMeta({ name: "a" })]);
    removeSubscription.mockRejectedValueOnce(new Error("delete failed"));

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("a")).toBeInTheDocument();
    });
    fireEvent.click(view.getByRole("button", { name: t("common.delete") }));
    await waitFor(() => {
      expect(screen.getByRole("alertdialog")).toBeInTheDocument();
    });
    fireEvent.click(
      within(screen.getByRole("alertdialog")).getByRole("button", {
        name: t("common.delete"),
      }),
    );

    await waitFor(() => {
      expect(removeSubscription).toHaveBeenCalled();
      expect(view.getByTestId("error-toast")).toHaveTextContent("delete failed");
    });
  });

  it("does not show the subscription last error in the list", async () => {
    listSubscriptions.mockResolvedValue([
      sampleMeta({
        name: "failed",
        last_error: {
          key: "error.sub.fetch_failed",
          params: { detail: "fetch failed: certificate unknown issuer" },
        },
      }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("failed")).toBeInTheDocument();
    });
    expect(view.queryByText(t("error.sub.fetch_failed"))).not.toBeInTheDocument();
    expect(view.queryByText(/certificate unknown issuer/)).not.toBeInTheDocument();
  });

  it("shows the parsed usage and expiry for an embedded entry, not the raw text", async () => {
    const otherId = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff";
    listSubscriptions.mockResolvedValue([
      sampleMeta({
        // A date far enough out that "not expired" cannot age into a failure.
        provider_info: ["Traffic: 10 GB | 100 GB", "Expire: 2099-01-01"],
        provider_lines: [
          { text: "Traffic: 10 GB | 100 GB", role: "quota", long_term: false },
          { text: "Expire: 2099-01-01", role: "expiry", long_term: false },
        ],
      }),
      sampleMeta({ id: otherId, name: "sub-b", active: false }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });
    const usage = t("subs.trafficUsedTotal", {
      used: "10GB",
      total: "100GB",
    });
    const expiry = t("subs.trafficExpire", { date: "Jan 1, 2099" });
    // Both values share one line: usage then the expiry.
    expect(view.getByText(usage, { exact: false }).textContent).toBe(
      `${usage} · ${expiry}`,
    );
    expect(view.queryByText("Traffic: 10 GB | 100 GB")).toBeNull();
    expect(view.queryByTestId(`sub-traffic-${otherId}`)).toBeNull();
    // Remaining quota washes the row like a connection, green while well under
    // the limit. 10/100 used leaves 90%.
    const row = view.getByText("sub-a").closest("[data-slot=item]");
    const wash = view.getByTestId(`sub-remaining-${sampleMeta().id}`);
    expect(row).toHaveClass("bg-muted");
    expect(wash).toHaveStyle({ width: "90%" });
    expect(wash.className).toContain("from-ok/5");
    expect(wash.className).toContain("to-ok/20");
    expect(view.queryByRole("progressbar")).toBeNull();
    expect(view.queryByTestId(`sub-remaining-${otherId}`)).toBeNull();
  });

  it("merges header counters with a long-term expiry entry", async () => {
    listSubscriptions.mockResolvedValue([
      sampleMeta({
        userinfo: {
          upload: 7_118_713,
          download: 383_477_544,
          total: 1_099_511_627_776,
          expire: null,
        },
        provider_info: ["剩余流量：99 GB", "套餐到期：长期有效"],
        provider_lines: [
          { text: "剩余流量：99 GB", role: "remaining", long_term: false },
          { text: "套餐到期：长期有效", role: "expiry", long_term: true },
        ],
      }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });
    const usage = t("subs.trafficUsedTotal", {
      used: "372.5MB",
      total: "1TB",
    });
    expect(view.getByText(usage, { exact: false }).textContent).toBe(
      `${usage} · ${t("subs.trafficNeverExpires")}`,
    );
  });

  it("words a past expiry as expired, in the plain text colour", async () => {
    const past = Math.floor(new Date(2026, 0, 1, 12, 0, 0).getTime() / 1000);
    listSubscriptions.mockResolvedValue([
      sampleMeta({
        userinfo: { upload: 0, download: 0, total: 0, expire: past },
      }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });
    const line = view.getByText(t("subs.trafficExpired", { date: "Jan 1, 2026" }));
    expect(line.className).not.toContain("text-destructive");
    expect(line.querySelector(".text-destructive")).toBeNull();
  });

  it("renders legacy payloads without new fields (stale backend)", async () => {
    listSubscriptions.mockResolvedValue([
      {
        id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        name: "legacy",
        url: "https://example.com/a",
        enabled: true,
        format: "clash",
        node_count: 5,
        last_updated: null,
        last_error: null,
        etag: null,
        last_modified: null,
      },
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("legacy")).toBeInTheDocument();
    });
    // No update time, so the row does not invent a stats line from the old fields.
    expect(container.querySelector("[data-slot=item-description]")).toBeNull();
  });

  it("imports with auto-update when the import dropdown picks an interval", async () => {
    listSubscriptions.mockResolvedValue([]);
    const add = vi.mocked(api.addSubscription).mockResolvedValue({
      ...sampleMeta(),
      auto_update: true,
    });

    render(<Subscriptions />);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: t("subs.importTitle") })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: t("subs.importTitle") }));
    const dialog = await screen.findByRole("dialog");
    const choice = within(dialog).getByRole("combobox", { name: t("subs.autoUpdate") });
    expect(choice).toHaveTextContent(intervalLabel("twelve_hours"));
    // "Never" is the first option, then the intervals.
    const list = await openSelectList(choice);
    expect(within(list).getAllByRole("option")[0]).toHaveTextContent(
      autoUpdateNeverLabel(),
    );
    fireEvent.click(within(list).getByRole("option", { name: intervalLabel("six_hours") }));

    fireEvent.change(
      within(dialog).getByPlaceholderText(t("subs.urlPlaceholder")),
      { target: { value: "https://example.com/new" } },
    );
    fireEvent.click(within(dialog).getByRole("button", { name: t("subs.importAction") }));

    await waitFor(() => {
      expect(add).toHaveBeenCalledWith(
        "https://example.com/new",
        undefined,
        true,
        "six_hours",
      );
    });
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });
  });

  it("imports with auto-update off when the import dropdown stays on Never", async () => {
    listSubscriptions.mockResolvedValue([]);
    const add = vi.mocked(api.addSubscription).mockResolvedValue(sampleMeta());

    render(<Subscriptions />);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: t("subs.importTitle") })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: t("subs.importTitle") }));
    const dialog = await screen.findByRole("dialog");
    await pickSelectOption(
      within(dialog).getByRole("combobox", { name: t("subs.autoUpdate") }),
      autoUpdateNeverLabel(),
    );
    fireEvent.change(
      within(dialog).getByPlaceholderText(t("subs.urlPlaceholder")),
      { target: { value: "https://example.com/new" } },
    );
    fireEvent.click(within(dialog).getByRole("button", { name: t("subs.importAction") }));

    await waitFor(() => {
      expect(add).toHaveBeenCalledWith(
        "https://example.com/new",
        undefined,
        false,
        "twelve_hours",
      );
    });
  });

  it("imports a sing-box config file from the import dialog", async () => {
    listSubscriptions.mockResolvedValue([]);
    const importFile = vi.mocked(api.importSubscriptionFile).mockResolvedValue(
      sampleMeta({ name: "tokyo", source: "file" }),
    );
    const content = JSON.stringify({
      outbounds: [{ type: "socks", tag: "n1", server: "1.1.1.1", server_port: 1 }],
    });

    render(<Subscriptions />);
    await waitFor(() => {
      expect(screen.getByRole("button", { name: t("subs.importTitle") })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: t("subs.importTitle") }));
    const dialog = await screen.findByRole("dialog");
    fireEvent.click(within(dialog).getByRole("button", { name: t("subs.importFromFile") }));
    const input = within(dialog).getByLabelText(t("subs.importFileLabel"));
    const file = new File([content], "tokyo.json", { type: "application/json" });
    fireEvent.change(input, { target: { files: [file] } });
    fireEvent.click(within(dialog).getByRole("button", { name: t("subs.importAction") }));

    await waitFor(() => {
      expect(importFile).toHaveBeenCalledWith(content, "tokyo");
    });
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });
  });

  it("imports a subscription link scanned from a QR code on the phone", async () => {
    phoneShell.value = true;
    listSubscriptions.mockResolvedValue([]);
    const add = vi.mocked(api.addSubscription).mockResolvedValue(sampleMeta());
    const stop = vi.fn();
    const getUserMedia = vi.fn().mockResolvedValue({
      getTracks: () => [{ stop }],
    });
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: { getUserMedia },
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
    const play = vi
      .spyOn(HTMLMediaElement.prototype, "play")
      .mockResolvedValue(undefined);

    try {
      render(<Subscriptions />);
      await waitFor(() => {
        expect(screen.getByRole("button", { name: t("subs.importTitle") })).toBeInTheDocument();
      });
      fireEvent.click(screen.getByRole("button", { name: t("subs.importTitle") }));
      const dialog = await screen.findByRole("dialog");
      fireEvent.click(within(dialog).getByRole("button", { name: t("subs.importFromQr") }));
      const scanner = within(dialog).getByTestId("sub-import-qr-screen");
      expect(within(scanner).getByTestId("sub-import-qr-video")).toBeInTheDocument();
      expect(within(scanner).getByRole("button", { name: t("subs.importQrAlbum") })).toBeInTheDocument();
      expect(await within(dialog).findByLabelText(t("subs.url"))).toHaveValue(
        "https://example.com/from-qr",
      );
      expect(within(dialog).queryByTestId("sub-import-qr-screen")).not.toBeInTheDocument();
      expect(within(dialog).getByLabelText(t("subs.name"))).toHaveValue("Home");
      fireEvent.click(within(dialog).getByRole("button", { name: t("subs.importAction") }));
      await waitFor(() => {
        expect(add).toHaveBeenCalledWith(
          "https://example.com/from-qr",
          "Home",
          false,
          "twelve_hours",
        );
      });
      await waitFor(() => {
        expect(stop).toHaveBeenCalled();
      });
    } finally {
      play.mockRestore();
      vi.unstubAllGlobals();
      if (readyState) {
        Object.defineProperty(HTMLMediaElement.prototype, "readyState", readyState);
      }
    }
  });

  it("decodes a camera frame when the platform QR detector is missing", async () => {
    phoneShell.value = true;
    listSubscriptions.mockResolvedValue([]);
    const add = vi.mocked(api.addSubscription).mockResolvedValue(sampleMeta());
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: {
        getUserMedia: vi.fn().mockResolvedValue({ getTracks: () => [{ stop: vi.fn() }] }),
      },
    });
    decodeQr.mockReturnValue({ data: "https://example.com/from-frame" });
    const readyState = Object.getOwnPropertyDescriptor(
      HTMLMediaElement.prototype,
      "readyState",
    );
    const play = vi.spyOn(HTMLMediaElement.prototype, "play").mockImplementation(function (
      this: HTMLMediaElement,
    ) {
      Object.defineProperty(this, "readyState", { configurable: true, value: 2 });
      Object.defineProperty(this, "videoWidth", { configurable: true, value: 32 });
      Object.defineProperty(this, "videoHeight", { configurable: true, value: 32 });
      return Promise.resolve();
    });
    const getContext = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
      drawImage: () => undefined,
      getImageData: () => ({ data: new Uint8ClampedArray(16), width: 2, height: 2 }),
    } as unknown as CanvasRenderingContext2D);

    try {
      render(<Subscriptions />);
      fireEvent.click(await screen.findByRole("button", { name: t("subs.importTitle") }));
      const dialog = await screen.findByRole("dialog");
      fireEvent.click(within(dialog).getByRole("button", { name: t("subs.importFromQr") }));
      expect(within(dialog).getByTestId("sub-import-qr-video")).toBeInTheDocument();
      expect(await within(dialog).findByLabelText(t("subs.url"))).toHaveValue(
        "https://example.com/from-frame",
      );
      expect(within(dialog).queryByTestId("sub-import-qr-screen")).not.toBeInTheDocument();
      await waitFor(() => {
        expect(decodeQr).toHaveBeenCalled();
      });
      fireEvent.click(within(dialog).getByRole("button", { name: t("subs.importAction") }));
      await waitFor(() => {
        expect(add).toHaveBeenCalledWith(
          "https://example.com/from-frame",
          undefined,
          false,
          "twelve_hours",
        );
      });
    } finally {
      decodeQr.mockReset();
      decodeQr.mockReturnValue(null);
      play.mockRestore();
      getContext.mockRestore();
      if (readyState) {
        Object.defineProperty(HTMLMediaElement.prototype, "readyState", readyState);
      }
    }
  });

  it("imports a subscription QR chosen from the album", async () => {
    phoneShell.value = true;
    listSubscriptions.mockResolvedValue([]);
    const add = vi.mocked(api.addSubscription).mockResolvedValue(sampleMeta());
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: { getUserMedia: vi.fn(() => new Promise(() => {})) },
    });
    decodeQr.mockReturnValue({ data: "https://example.com/from-album" });
    class FakeImage {
      naturalWidth = 64;
      naturalHeight = 64;
      onload: (() => void) | null = null;
      onerror: (() => void) | null = null;
      set src(_value: string) {
        queueMicrotask(() => this.onload?.());
      }
    }
    vi.stubGlobal("Image", FakeImage);
    const getContext = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
      drawImage: () => undefined,
      getImageData: () => ({ data: new Uint8ClampedArray(16), width: 2, height: 2 }),
    } as unknown as CanvasRenderingContext2D);

    try {
      render(<Subscriptions />);
      fireEvent.click(await screen.findByRole("button", { name: t("subs.importTitle") }));
      const dialog = await screen.findByRole("dialog", { name: t("subs.importTitle") });
      fireEvent.click(within(dialog).getByRole("button", { name: t("subs.importFromQr") }));
      fireEvent.change(within(dialog).getByTestId("sub-import-qr-album"), {
        target: { files: [new File(["png"], "code.png", { type: "image/png" })] },
      });
      expect(await within(dialog).findByLabelText(t("subs.url"))).toHaveValue(
        "https://example.com/from-album",
      );
      expect(within(dialog).queryByTestId("sub-import-qr-screen")).not.toBeInTheDocument();
      fireEvent.click(within(dialog).getByRole("button", { name: t("subs.importAction") }));
      await waitFor(() => {
        expect(add).toHaveBeenCalledWith(
          "https://example.com/from-album",
          undefined,
          false,
          "twelve_hours",
        );
      });
    } finally {
      decodeQr.mockReset();
      decodeQr.mockReturnValue(null);
      getContext.mockRestore();
    }
  });

  it("treats album as a scanned demo subscription when a demo result is provided", async () => {
    phoneShell.value = true;
    listSubscriptions.mockResolvedValue([]);
    Object.defineProperty(navigator, "mediaDevices", {
      configurable: true,
      value: { getUserMedia: vi.fn(() => new Promise(() => {})) },
    });

    render(
      <Subscriptions
        demoAlbumScan={{
          kind: "url",
          url: "https://demo.ice-box.dev/airport.yaml",
          name: "Demo Airport",
        }}
      />,
    );
    fireEvent.click(await screen.findByRole("button", { name: t("subs.importTitle") }));
    const dialog = await screen.findByRole("dialog", { name: t("subs.importTitle") });
    fireEvent.click(within(dialog).getByRole("button", { name: t("subs.importFromQr") }));
    fireEvent.click(screen.getByRole("button", { name: t("subs.importQrAlbum") }));
    expect(dialog).toBeInTheDocument();
    expect(await within(dialog).findByLabelText(t("subs.url"))).toHaveValue(
      "https://demo.ice-box.dev/airport.yaml",
    );
    expect(within(dialog).getByLabelText(t("subs.name"))).toHaveValue("Demo Airport");
    expect(within(dialog).getByRole("button", { name: t("subs.importFromUrl") })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    expect(decodeQr).not.toHaveBeenCalled();
  });

  it("imports a subscription handed off from the home scanner", async () => {
    phoneShell.value = true;
    listSubscriptions.mockResolvedValue([]);
    const add = vi.mocked(api.addSubscription).mockResolvedValue(sampleMeta());
    const consumed = vi.fn();
    const seed = {
      kind: "url" as const,
      url: "https://example.com/from-home",
      name: "Home",
    };
    render(<Subscriptions importSeed={seed} onImportSeedConsumed={consumed} />);
    const dialog = await screen.findByRole("dialog", { name: t("subs.importTitle") });
    expect(within(dialog).getByLabelText(t("subs.url"))).toHaveValue(seed.url);
    expect(within(dialog).getByLabelText(t("subs.name"))).toHaveValue("Home");
    expect(consumed).toHaveBeenCalled();
    fireEvent.click(within(dialog).getByRole("button", { name: t("subs.importAction") }));
    await waitFor(() => {
      expect(add).toHaveBeenCalledWith(seed.url, "Home", false, "twelve_hours");
    });
    expect(vi.mocked(clearNodesSnapshot)).toHaveBeenCalled();
  });

  it("hides refresh and the subscription link for a file import", async () => {
    listSubscriptions.mockResolvedValue([
      sampleMeta({ name: "local", source: "file", auto_update: false }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("local")).toBeInTheDocument();
    });
    expect(view.getByText(t("subs.fileBadge"))).toBeInTheDocument();
    const row = view.getByText("local").closest("[data-slot=item]") as HTMLElement;
    expect(within(row).queryByRole("button", { name: t("common.update") })).not.toBeInTheDocument();
    expect(within(row).queryByRole("combobox", { name: t("subs.autoUpdate") })).not.toBeInTheDocument();

    fireEvent.click(within(row).getByRole("button", { name: t("subs.share") }));
    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).queryByRole("button", { name: t("subs.shareCopyUrl") })).not.toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: t("subs.shareCopySingbox") })).toBeInTheDocument();
    expect(within(dialog).getByText(t("subs.shareDescFile"))).toBeInTheDocument();
  });

  it("changes auto-update from a subscription row dropdown", async () => {
    const setAutoUpdate = vi.fn().mockResolvedValue({});
    vi.mocked(api.setSubscriptionAutoUpdate).mockImplementation(setAutoUpdate);
    listSubscriptions.mockResolvedValue([
      sampleMeta({ name: "a", auto_update: true, id: "11111111-1111-1111-1111-111111111111" }),
      sampleMeta({
        name: "b",
        auto_update: false,
        auto_update_interval: "six_hours",
        id: "22222222-2222-2222-2222-222222222222",
      }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("b")).toBeInTheDocument();
    });

    const rowA = view.getByText("a").closest("[data-slot=item]") as HTMLElement;
    const dropdownA = within(rowA).getByRole("combobox", { name: t("subs.autoUpdate") });
    expect(dropdownA).toHaveTextContent(intervalLabel("one_hour"));

    // Turning auto-update off keeps the frequency the user had picked.
    await pickSelectOption(dropdownA, autoUpdateNeverLabel());
    await waitFor(() => {
      expect(setAutoUpdate).toHaveBeenCalledWith(
        "11111111-1111-1111-1111-111111111111",
        false,
        "one_hour",
      );
    });

    // A subscription that is off shows "Never", and turning it back on saves
    // the interval it still stores.
    const rowB = view.getByText("b").closest("[data-slot=item]") as HTMLElement;
    const dropdownB = within(rowB).getByRole("combobox", { name: t("subs.autoUpdate") });
    expect(dropdownB).toHaveTextContent(autoUpdateNeverLabel());
    await pickSelectOption(dropdownB, intervalLabel("six_hours"));
    await waitFor(() => {
      expect(setAutoUpdate).toHaveBeenCalledWith(
        "22222222-2222-2222-2222-222222222222",
        true,
        "six_hours",
      );
    });
  });

  it("activates a subscription by clicking the row surface only", async () => {
    const setActive = vi.fn().mockResolvedValue({});
    vi.mocked(api.setSubscriptionActive).mockImplementation(setActive);
    listSubscriptions.mockResolvedValue([
      sampleMeta({ name: "a", active: true, id: "11111111-1111-1111-1111-111111111111" }),
      sampleMeta({ name: "b", active: false, id: "22222222-2222-2222-2222-222222222222" }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("b")).toBeInTheDocument();
    });
    const rowA = view.getByText("a").closest("[data-slot=item]") as HTMLElement;
    const rowB = view.getByText("b").closest("[data-slot=item]") as HTMLElement;
    // Activation has no control of its own; the row's only control is the
    // auto-update dropdown.
    expect(within(rowB).queryAllByRole("switch")).toHaveLength(0);
    expect(within(rowB).getByRole("combobox", { name: t("subs.autoUpdate") })).toBeInTheDocument();
    expect(rowA).toHaveAttribute("aria-current", "true");
    expect(rowB).not.toHaveAttribute("aria-current");

    // Clicking the already-active row or a control inside a row does nothing.
    fireEvent.click(rowA);
    const autoUpdate = within(rowB).getByRole("combobox", { name: t("subs.autoUpdate") });
    await pickSelectOption(autoUpdate, intervalLabel("six_hours"));
    await waitFor(() => expect(autoUpdate).toBeEnabled());
    expect(setActive).not.toHaveBeenCalled();

    fireEvent.click(within(rowB).getByText("b"));
    await waitFor(() => {
      expect(setActive).toHaveBeenCalledWith(
        "22222222-2222-2222-2222-222222222222",
        true,
      );
    });
    expect(setActive).toHaveBeenCalledTimes(1);
  });

  it("activates an inactive row through its named activate button", async () => {
    const setActive = vi.fn().mockResolvedValue({});
    vi.mocked(api.setSubscriptionActive).mockImplementation(setActive);
    listSubscriptions.mockResolvedValue([
      sampleMeta({ name: "b", active: false, id: "22222222-2222-2222-2222-222222222222" }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("b")).toBeInTheDocument();
    });
    const activate = view.getByRole("button", {
      name: t("subs.activateRow", { name: "b" }),
    });
    fireEvent.click(activate);
    await waitFor(() => {
      expect(setActive).toHaveBeenCalledWith(
        "22222222-2222-2222-2222-222222222222",
        true,
      );
    });
    expect(setActive).toHaveBeenCalledTimes(1);
  });

  it("gives the active row no activate button", async () => {
    listSubscriptions.mockResolvedValue([
      sampleMeta({ name: "a", active: true }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("a")).toBeInTheDocument();
    });
    expect(
      view.queryByRole("button", { name: t("subs.activateRow", { name: "a" }) }),
    ).not.toBeInTheDocument();
  });

  it("does not activate a row when the click ends a text selection", async () => {
    const setActive = vi.fn().mockResolvedValue({});
    vi.mocked(api.setSubscriptionActive).mockImplementation(setActive);
    listSubscriptions.mockResolvedValue([
      sampleMeta({ name: "b", active: false }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("b")).toBeInTheDocument();
    });
    const name = view.getByText("b");
    const range = document.createRange();
    range.selectNodeContents(name);
    window.getSelection()?.removeAllRanges();
    window.getSelection()?.addRange(range);

    fireEvent.click(name);
    expect(setActive).not.toHaveBeenCalled();
    window.getSelection()?.removeAllRanges();
  });

  it("copies the subscription link and the sing-box config from the share dialog", async () => {
    const secondId = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff";
    copySubscriptionShare.mockResolvedValue(undefined);
    listSubscriptions.mockResolvedValue([
      sampleMeta({ name: "sub-a" }),
      sampleMeta({ id: secondId, name: "sub-b", active: false, url: "https://example.com/redacted" }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-b")).toBeInTheDocument();
    });
    const rowB = view.getByText("sub-b").closest("[data-slot=item]") as HTMLElement;
    fireEvent.click(within(rowB).getByRole("button", { name: t("subs.share") }));

    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByText(t("subs.shareTitle", { name: "sub-b" }))).toBeInTheDocument();
    expect(copySubscriptionShare).not.toHaveBeenCalled();

    fireEvent.click(within(dialog).getByRole("button", { name: t("subs.shareCopyUrl") }));
    await waitFor(() => {
      expect(copySubscriptionShare).toHaveBeenCalledWith(secondId, "url");
    });
    expect(within(dialog).getByRole("button", { name: t("subs.shareCopyUrl") })).toHaveTextContent(
      t("subs.shareCopied"),
    );

    fireEvent.click(within(dialog).getByRole("button", { name: t("subs.shareCopySingbox") }));
    await waitFor(() => {
      expect(copySubscriptionShare).toHaveBeenCalledWith(secondId, "singbox");
    });
    expect(
      within(dialog).getByRole("button", { name: t("subs.shareCopySingbox") }),
    ).toHaveTextContent(t("subs.shareCopied"));
  });

  it("closes the share dialog when the backdrop is clicked", async () => {
    listSubscriptions.mockResolvedValue([sampleMeta({ name: "sub-a" })]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });
    fireEvent.click(view.getByRole("button", { name: t("subs.share") }));
    expect(await screen.findByRole("alertdialog")).toBeInTheDocument();

    const overlay = document.querySelector("[data-slot=alert-dialog-overlay]");
    expect(overlay).not.toBeNull();
    fireEvent.click(overlay!);

    await waitFor(() => {
      expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
    });
  });

  it("exports the sing-box config from the share dialog", async () => {
    exportSubscriptionSingbox.mockResolvedValue("cancelled");
    listSubscriptions.mockResolvedValue([sampleMeta({ name: "sub-a" })]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });
    fireEvent.click(view.getByRole("button", { name: t("subs.share") }));
    const dialog = await screen.findByRole("alertdialog");
    const exportButton = within(dialog).getByRole("button", {
      name: t("subs.shareExportSingbox"),
    });

    fireEvent.click(exportButton);
    await waitFor(() => {
      expect(exportSubscriptionSingbox).toHaveBeenCalledWith(
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        "sub-a",
        t("subs.shareExportSingbox"),
      );
    });
    expect(exportButton).toHaveTextContent(t("subs.shareExportSingbox"));

    exportSubscriptionSingbox.mockResolvedValue("saved");
    fireEvent.click(exportButton);
    await waitFor(() => {
      expect(exportButton).toHaveTextContent(t("subs.shareExported"));
    });
  });

  it("shows a failure when sharing cannot be copied", async () => {
    copySubscriptionShare.mockRejectedValue({
      code: "config.invalid",
      message: "clipboard unavailable",
    });
    listSubscriptions.mockResolvedValue([sampleMeta({ name: "sub-a" })]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("sub-a")).toBeInTheDocument();
    });
    fireEvent.click(view.getByRole("button", { name: t("subs.share") }));
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(within(dialog).getByRole("button", { name: t("subs.shareCopyUrl") }));

    await waitFor(() => {
      expect(within(dialog).getByRole("alert")).toHaveTextContent(t("subs.shareCopyFailed"));
    });
  });

  it("marks subscription parse warnings as selectable for copying", async () => {
    listSubscriptions.mockResolvedValue([
      sampleMeta({
        name: "sub-warn",
        parse_warnings: ["skipped unsupported outbound: wireguard"],
      }),
    ]);

    const { container } = render(<Subscriptions />);
    const view = within(container);
    const warning = await view.findByText("skipped unsupported outbound: wireguard");
    expect(warning).toHaveAttribute("data-selectable");
  });
});
