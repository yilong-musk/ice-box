// SPDX-License-Identifier: GPL-3.0-or-later

import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, afterEach, describe, expect, it, vi } from "vitest";
import { t, isMessageKey } from "../lib/i18n";
import { ruleTypeLabel } from "../lib/rules";
import {
  clearRulesSnapshot,
  readRulesSnapshot,
  writeRulesSnapshot,
} from "../lib/pageSnapshots";
import {
  installTitlebarActionsSlot,
  removeTitlebarActionsSlot,
  titlebarActionsSlot,
} from "../test/titlebar";
import { openSelectList, pickSelectOption } from "@/test/pickSelect";
import { Rules } from "./Rules";

const phoneShell = vi.hoisted(() => ({ value: false }));

vi.mock("@platform/shell", () => ({
  isPhoneShell: () => phoneShell.value,
}));

const getRuleOverview = vi.fn();
const listRules = vi.fn();
const setRuleDisabled = vi.fn();
const addCustomRule = vi.fn();
const updateCustomRule = vi.fn();
const removeCustomRule = vi.fn();
const listNodes = vi.fn();
const listenStateChanged = vi.fn();
const getRuleSetStatus = vi.fn();
const refreshRuleSets = vi.fn();
const releaseRuleSearch = vi.fn();

vi.mock("../api/client", () => ({
  api: {
    getRuleOverview: (...args: unknown[]) => getRuleOverview(...args),
    listRules: (...args: unknown[]) => listRules(...args),
    setRuleDisabled: (...args: unknown[]) => setRuleDisabled(...args),
    addCustomRule: (...args: unknown[]) => addCustomRule(...args),
    updateCustomRule: (...args: unknown[]) => updateCustomRule(...args),
    removeCustomRule: (...args: unknown[]) => removeCustomRule(...args),
    listNodes: (...args: unknown[]) => listNodes(...args),
    listenStateChanged: (...args: unknown[]) => listenStateChanged(...args),
    getRuleSetStatus: (...args: unknown[]) => getRuleSetStatus(...args),
    refreshRuleSets: (...args: unknown[]) => refreshRuleSets(...args),
    releaseRuleSearch: (...args: unknown[]) => releaseRuleSearch(...args),
  },
  formatInvokeError: (err: unknown) => {
    if (err && typeof err === "object") {
      const o = err as { code?: string; message?: string };
      if (typeof o.code === "string") {
        const key = `error.${o.code}`;
        if (isMessageKey(key)) return `${t(key)} (${o.code})`;
        if (typeof o.message === "string") return `${o.code}: ${o.message}`;
      }
      if (typeof o.message === "string") return o.message;
    }
    return String(err);
  },
}));

function sampleOverview(overrides: Partial<Record<string, unknown>> = {}) {
  return {
    total: 3,
    disabled: 1,
    custom: 1,
    rule_sets: 2,
    types: [
      { rule_type: "domain_suffix", count: 2 },
      { rule_type: "geoip", count: 1 },
    ],
    ...overrides,
  };
}

/** The custom fixture rule is inverted, so its summary is marked. */
const INVERTED_CUSTOM = t("rules.invertedSummary", { summary: "example.com" });

function sampleList(overrides: Partial<Record<string, unknown>> = {}) {
  return {
    total: 3,
    offset: 0,
    limit: 50,
    items: [
      {
        index: 0,
        fingerprint: "fp-1",
        rule: { domain_suffix: ["youtube.com"], outbound: "n1" },
        custom: false,
        disabled: false,
        rule_type: "domain_suffix",
      },
      {
        index: null,
        fingerprint: "fp-custom",
        rule: { domain: ["example.com"], invert: true, outbound: "block" },
        custom: true,
        disabled: false,
        rule_type: "domain",
      },
      {
        index: 2,
        fingerprint: "fp-3",
        rule: { geoip: ["us"], outbound: "direct" },
        custom: false,
        disabled: true,
        rule_type: "geoip",
      },
    ],
    ...overrides,
  };
}

describe("Rules", () => {
  beforeEach(() => {
    installTitlebarActionsSlot();
    vi.clearAllMocks();
    phoneShell.value = false;
    getRuleOverview.mockResolvedValue(sampleOverview());
    listRules.mockResolvedValue(sampleList());
    setRuleDisabled.mockResolvedValue({ ok: true, disabled: true });
    addCustomRule.mockResolvedValue({ ok: true, fingerprint: "fp-new" });
    updateCustomRule.mockResolvedValue({ ok: true, fingerprint: "fp-custom" });
    removeCustomRule.mockResolvedValue({ ok: true });
    listenStateChanged.mockResolvedValue(() => {});
    getRuleSetStatus.mockResolvedValue([]);
    refreshRuleSets.mockResolvedValue([]);
    releaseRuleSearch.mockResolvedValue(undefined);
    listNodes.mockResolvedValue([
      { tag: "n1", outbound_type: "socks", group_now: null, group_all: null },
      { tag: "Proxies", outbound_type: "selector", group_now: "n1", group_all: ["n1"] },
    ]);
  });

  afterEach(() => {
    removeTitlebarActionsSlot();
  });

  it("shows the outbound beside the actions on desktop", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    const outbound = await view.findByTitle("n1");
    expect(outbound.closest("[data-slot='item-actions']")).not.toBeNull();
    expect(view.queryAllByTestId("rule-outbound")).toHaveLength(0);
  });

  it("moves a long outbound under the match on the phone", async () => {
    phoneShell.value = true;
    const longOutbound = "🇯🇵 Tokyo / premium-edge-01 (vmess, IPLC, 10x)";
    listRules.mockResolvedValue(
      sampleList({
        total: 1,
        items: [
          {
            index: 0,
            fingerprint: "fp-long",
            rule: { domain_suffix: ["googleapis.com"], outbound: longOutbound },
            custom: false,
            disabled: false,
            rule_type: "domain_suffix",
          },
        ],
      }),
    );
    const { container } = render(<Rules />);
    const view = within(container);
    await view.findByText("googleapis.com");

    // The outbound is on the description line, truncated on its own, so it
    // does not take width from the match in the title.
    const line = view.getByTestId("rule-description");
    expect(line).toHaveTextContent(ruleTypeLabel("domain_suffix"));
    const outbound = view.getByTestId("rule-outbound");
    expect(line).toContainElement(outbound);
    expect(outbound).toHaveAttribute("title", longOutbound);
    expect(outbound).toHaveClass("truncate");
    // The flex row is an inner element, not the line-clamped description.
    expect(line).not.toHaveClass("flex");
    expect(outbound.parentElement).toHaveClass("flex");
    expect(container.querySelector("[data-slot='item-actions']")).not.toHaveTextContent(longOutbound);
  });

  it("shows an icon-only add button in the title bar on the phone", async () => {
    phoneShell.value = true;
    const { container } = render(<Rules />);
    const view = within(container);
    await view.findByText("youtube.com");

    const toolbar = view.getByTestId("rules-toolbar");
    expect(toolbar).toHaveClass("flex-nowrap");
    expect(within(toolbar).getByRole("searchbox")).toHaveClass("min-w-0");
    expect(within(toolbar).queryByRole("button", { name: t("rules.addCustom") })).toBeNull();

    // The add button sits in the header beside the page title, not in the
    // filter chips, compact as an icon with its label as the name.
    const filters = view.getByTestId("rules-filters");
    const group = within(filters).getByRole("radiogroup", { name: t("rules.filtersAria") });
    expect(group).toHaveClass("contents");
    expect(within(filters).queryByRole("button", { name: t("rules.addCustom") })).toBeNull();

    const add = screen.getByRole("button", { name: t("rules.addCustom") });
    expect(titlebarActionsSlot()).toContainElement(add);
    expect(add).toHaveAttribute("title", t("rules.addCustom"));
    expect(add.querySelector("svg")).not.toBeNull();
    expect(add).not.toHaveTextContent(t("rules.addCustom"));
    fireEvent.click(add);
    expect(await screen.findByRole("dialog")).toBeInTheDocument();
  });

  it("keeps the add button as an icon-only floating action on desktop", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await view.findByText("youtube.com");

    const toolbar = view.getByTestId("rules-toolbar");
    expect(toolbar).toHaveClass("flex-wrap");
    expect(within(toolbar).queryByRole("button", { name: t("rules.addCustom") })).toBeNull();
    expect(
      within(view.getByTestId("rules-filters")).queryByRole("button", { name: t("rules.addCustom") }),
    ).toBeNull();

    const add = screen.getByRole("button", { name: t("rules.addCustom") });
    expect(titlebarActionsSlot()).toContainElement(add);
    // The visible label carries no literal "+"; a drawn glyph supplies it.
    expect(t("rules.addCustom")).not.toContain("+");
    expect(add.querySelector("svg")).not.toBeNull();
    // Icon only: the name lives in the accessible name and tooltip.
    expect(add).toHaveTextContent("");
    expect(add).toHaveAttribute("aria-label", t("rules.addCustom"));
    expect(add).toHaveAttribute("title", t("rules.addCustom"));
    expect(add).toHaveAttribute("data-icon-only");
    expect(add).toHaveAttribute("data-variant", "outline");
    expect(view.getByTestId("rules-panel").contains(add)).toBe(false);
  });

  it("draws no arrow for an action-only rule on the phone", async () => {
    phoneShell.value = true;
    listRules.mockResolvedValue(
      sampleList({
        total: 1,
        items: [
          {
            index: 0,
            fingerprint: "fp-sniff",
            rule: { action: "sniff" },
            custom: false,
            disabled: false,
            rule_type: "other",
          },
        ],
      }),
    );
    const { container } = render(<Rules />);
    const view = within(container);
    await view.findByText("action: sniff");

    const line = view.getByTestId("rule-description");
    expect(line).toHaveTextContent(ruleTypeLabel("other"));
    expect(line).not.toHaveTextContent("→");
    expect(line).not.toHaveTextContent(t("common.dash"));
    expect(view.queryAllByTestId("rule-outbound")).toHaveLength(0);
  });

  it("renders rows, type chips and filters", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });
    expect(view.getByRole("radio", { name: `${ruleTypeLabel("domain_suffix")} 2` })).toBeInTheDocument();
    expect(view.getByRole("radio", { name: t("rules.typeAll") })).toBeInTheDocument();
    expect(view.getByRole("radio", { name: `${ruleTypeLabel("geoip")} 1` })).toBeInTheDocument();
    const chips = view.getByLabelText(t("rules.filtersAria"));
    const customFilter = view.getByRole("radio", { name: t("rules.customCount", { count: 1 }) });
    const disabledFilter = view.getByRole("radio", { name: t("rules.disabledCount", { count: 1 }) });
    expect(chips).toContainElement(customFilter);
    expect(chips).toContainElement(disabledFilter);
    expect(view.getByText(INVERTED_CUSTOM)).toBeInTheDocument();
    const customRow = view
      .getByText(INVERTED_CUSTOM)
      .closest("[data-slot=item]") as HTMLElement;
    const customMarker = within(customRow).getByText(t("rules.custom"));
    expect(customMarker).not.toHaveAttribute("data-slot", "badge");
    expect(container.querySelector(".node-table")).toBeNull();
    expect(view.getByRole("list", { name: t("rules.listAria") })).toBeInTheDocument();
    const ruleList = view.getByRole("list", { name: t("rules.listAria") });
    const scrollArea = ruleList.closest('[data-slot="scroll-area"]');
    expect(
      scrollArea?.querySelector('[data-slot="scroll-area-viewport"]'),
    ).toBeInTheDocument();
    expect(view.getByTestId("rules-panel")).toBeInTheDocument();
  });

  it("shows a loading line, not the empty state, before the first read lands", () => {
    getRuleOverview.mockReturnValue(new Promise(() => {}));
    listRules.mockReturnValue(new Promise(() => {}));
    const view = within(render(<Rules />).container);
    expect(view.getByText(t("rules.loading"))).toBeInTheDocument();
    expect(view.queryByText(t("rules.emptyTitle"))).toBeNull();
  });

  it("opens on the last unfiltered page while it reads the current one", async () => {
    writeRulesSnapshot({ overview: sampleOverview(), list: sampleList() });
    getRuleOverview.mockReturnValue(new Promise(() => {}));
    listRules.mockReturnValue(new Promise(() => {}));
    const view = within(render(<Rules />).container);
    expect(view.getByText("youtube.com")).toBeInTheDocument();
    expect(view.queryByText(t("rules.loading"))).toBeNull();
    await waitFor(() => expect(listRules).toHaveBeenCalledTimes(1));
  });

  it("keeps only the unfiltered first page as the snapshot", async () => {
    const view = within(render(<Rules />).container);
    await view.findByText("youtube.com");
    const first = readRulesSnapshot();
    expect(first?.list.items).toHaveLength(3);

    listRules.mockResolvedValue(sampleList({ total: 1, items: [] }));
    view.getByRole("radio", { name: t("rules.disabledCount", { count: 1 }) }).click();
    await waitFor(() => {
      const calls = listRules.mock.calls;
      const [lastRequest] = calls[calls.length - 1] ?? [];
      expect((lastRequest as { disabled: string } | undefined)?.disabled).toBe("disabled");
    });
    expect(readRulesSnapshot()).toBe(first);
  });

  it("keeps the rows when the pane is left and releases the backend copy", async () => {
    const { container, rerender } = render(<Rules active />);
    const view = within(container);
    await view.findByText("youtube.com");
    expect(releaseRuleSearch).not.toHaveBeenCalled();

    rerender(<Rules active={false} />);
    expect(releaseRuleSearch).toHaveBeenCalledTimes(1);
    expect(view.getByText("youtube.com")).toBeInTheDocument();
  });

  it("drops rows kept from before a subscription switch when shown again", async () => {
    const { container, rerender } = render(<Rules active />);
    const view = within(container);
    await view.findByText("youtube.com");
    rerender(<Rules active={false} />);

    // Another subscription went live while the page was away.
    act(() => clearRulesSnapshot());
    getRuleOverview.mockReturnValue(new Promise(() => {}));
    listRules.mockReturnValue(new Promise(() => {}));
    rerender(<Rules active />);

    expect(view.queryByText("youtube.com")).toBeNull();
    expect(view.getByText(t("rules.loading"))).toBeInTheDocument();
  });

  it("holds row actions until the rows shown have been refreshed", async () => {
    writeRulesSnapshot({ overview: sampleOverview(), list: sampleList() });
    let resolveList: (value: unknown) => void = () => {};
    listRules.mockReturnValue(new Promise((resolve) => (resolveList = resolve)));
    const view = within(render(<Rules />).container);

    // Rows from the snapshot are shown but not actionable yet.
    expect(view.getByText("youtube.com")).toBeInTheDocument();
    expect(view.getByRole("button", { name: t("common.disable") })).toBeDisabled();
    expect(view.getByRole("button", { name: t("common.delete") })).toBeDisabled();

    await act(async () => {
      resolveList(sampleList());
    });
    await waitFor(() =>
      expect(view.getByRole("button", { name: t("common.disable") })).toBeEnabled(),
    );
    expect(view.getByRole("button", { name: t("common.delete") })).toBeEnabled();
  });

  it("reloads the active subscription when the pane is reactivated", async () => {
    const { container, rerender } = render(<Rules active />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });
    const initialLoads = getRuleOverview.mock.calls.length;

    rerender(<Rules active={false} />);
    rerender(<Rules active />);

    await waitFor(() => {
      expect(getRuleOverview.mock.calls.length).toBeGreaterThan(initialLoads);
    });
  });

  it("re-reads the overview and list when a background update is announced", async () => {
    let announce: () => void = () => {};
    listenStateChanged.mockImplementation((handler: () => void) => {
      announce = handler;
      return Promise.resolve(() => {});
    });
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });
    expect(view.getByRole("radio", { name: `${ruleTypeLabel("geoip")} 1` })).toBeInTheDocument();
    expect(getRuleOverview).toHaveBeenCalledTimes(1);

    // A subscription auto-update added a geoip rule while the page stayed open.
    getRuleOverview.mockResolvedValue(
      sampleOverview({
        total: 4,
        types: [
          { rule_type: "domain_suffix", count: 2 },
          { rule_type: "geoip", count: 2 },
        ],
      }),
    );
    listRules.mockResolvedValue(sampleList({ total: 4 }));
    act(() => announce());

    await waitFor(() => {
      expect(view.getByRole("radio", { name: `${ruleTypeLabel("geoip")} 2` })).toBeInTheDocument();
    });
    expect(getRuleOverview).toHaveBeenCalledTimes(2);
  });

  it("stops listening for announcements while the pane is inactive", async () => {
    const off = vi.fn();
    listenStateChanged.mockResolvedValue(off);
    const { container, rerender } = render(<Rules active />);
    await waitFor(() => {
      expect(within(container).getByText("youtube.com")).toBeInTheDocument();
    });
    await waitFor(() => expect(listenStateChanged).toHaveBeenCalledTimes(1));

    rerender(<Rules active={false} />);
    await waitFor(() => expect(off).toHaveBeenCalledTimes(1));
  });

  it("filters disabled rules from the chip next to type filters", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });

    view.getByRole("radio", { name: t("rules.disabledCount", { count: 1 }) }).click();

    await waitFor(() => {
      const calls = listRules.mock.calls;
      const call = calls[calls.length - 1]?.[0] as { disabled: string };
      expect(call.disabled).toBe("disabled");
    });
  });

  it("filters custom rules from the quick filter toggle", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });

    view.getByRole("radio", { name: t("rules.customCount", { count: 1 }) }).click();

    await waitFor(() => {
      const calls = listRules.mock.calls;
      const call = calls[calls.length - 1]?.[0] as { custom: boolean | null };
      expect(call.custom).toBe(true);
    });
  });

  it("keeps quick filters exclusive so they never combine into an empty list", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });
    const lastCall = () => {
      const calls = listRules.mock.calls;
      return calls[calls.length - 1]?.[0] as {
        type: string | null;
        custom: boolean | null;
        disabled: string;
      };
    };
    const geoip = view.getByRole("radio", { name: `${ruleTypeLabel("geoip")} 1` });
    const custom = view.getByRole("radio", { name: t("rules.customCount", { count: 1 }) });
    const disabled = view.getByRole("radio", { name: t("rules.disabledCount", { count: 1 }) });

    fireEvent.click(geoip);
    await waitFor(() => expect(lastCall().type).toBe("geoip"));

    fireEvent.click(custom);
    await waitFor(() => expect(lastCall()).toMatchObject({ type: null, custom: true, disabled: "all" }));
    expect(geoip).toHaveAttribute("aria-checked", "false");
    expect(custom).toHaveAttribute("aria-checked", "true");

    fireEvent.click(disabled);
    await waitFor(() => expect(lastCall()).toMatchObject({ type: null, custom: null, disabled: "disabled" }));
    expect(custom).toHaveAttribute("aria-checked", "false");

    fireEvent.click(geoip);
    await waitFor(() => expect(lastCall()).toMatchObject({ type: "geoip", custom: null, disabled: "all" }));
    expect(disabled).toHaveAttribute("aria-checked", "false");
  });

  it("debounces keyword search and sends server-side filters", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });

    view.getByLabelText(t("rules.searchAria")).focus();
    fireEvent.change(view.getByLabelText(t("rules.searchAria")), {
      target: { value: "goo" },
    });

    await waitFor(() => {
      const calls = listRules.mock.calls;
      const call = calls[calls.length - 1]?.[0] as {
        keyword: string | null;
      };
      expect(call.keyword).toBe("goo");
    });
    expect(listRules).toHaveBeenCalledTimes(2);
    expect(getRuleOverview).toHaveBeenCalledTimes(1);
  });

  it("does not query on each keystroke or reload the overview for search", async () => {
    const view = render(<Rules />);
    await waitFor(() => expect(view.getByText("youtube.com")).toBeInTheDocument());
    vi.useFakeTimers();
    try {
      listRules.mockClear();
      getRuleOverview.mockClear();
      const input = view.getByLabelText(t("rules.searchAria"));
      fireEvent.change(input, { target: { value: "g" } });
      await act(async () => { vi.advanceTimersByTime(200); });
      fireEvent.change(input, { target: { value: "goo" } });
      await act(async () => { vi.advanceTimersByTime(299); });
      expect(listRules).not.toHaveBeenCalled();
      await act(async () => { vi.advanceTimersByTime(1); });
      expect(listRules).toHaveBeenCalledTimes(1);
      expect(listRules).toHaveBeenLastCalledWith(expect.objectContaining({ keyword: "goo", offset: 0 }));
      expect(getRuleOverview).not.toHaveBeenCalled();
    } finally {
      view.unmount();
      vi.useRealTimers();
    }
  });

  it("disables a rule and refreshes", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });

    const row = view.getByText("youtube.com").closest("[data-slot=item]") as HTMLElement;
    within(row).getByRole("button", { name: t("common.disable") }).click();

    await waitFor(() => {
      expect(setRuleDisabled).toHaveBeenCalledWith("fp-1", true);
    });
    await waitFor(() => {
      expect(getRuleOverview.mock.calls.length).toBeGreaterThanOrEqual(2);
    });
  });

  it("renders row actions as icon buttons", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText(INVERTED_CUSTOM)).toBeInTheDocument();
    });

    const customRow = view
      .getByText(INVERTED_CUSTOM)
      .closest("[data-slot=item]") as HTMLElement;
    const builtinRow = view
      .getByText("youtube.com")
      .closest("[data-slot=item]") as HTMLElement;
    const disabledRow = view
      .getByText("us")
      .closest("[data-slot=item]") as HTMLElement;
    const actions: Array<[HTMLElement, string]> = [
      [customRow, t("common.edit")],
      [customRow, t("common.delete")],
      [builtinRow, t("common.disable")],
      [disabledRow, t("common.enable")],
    ];

    for (const [row, label] of actions) {
      const button = within(row).getByRole("button", { name: label });
      expect(button.querySelector("svg")).toBeInTheDocument();
      expect(button).not.toHaveTextContent(label);
      expect(button).toHaveAttribute("title", label);
    }
  });

  it("edits a custom rule instead of disabling it", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText(INVERTED_CUSTOM)).toBeInTheDocument();
    });

    const row = view.getByText(INVERTED_CUSTOM).closest("[data-slot=item]") as HTMLElement;
    expect(
      within(row).queryByRole("button", { name: t("common.disable") }),
    ).not.toBeInTheDocument();
    fireEvent.click(within(row).getByRole("button", { name: t("common.edit") }));

    await waitFor(() => {
      expect(screen.getByRole("dialog")).toBeInTheDocument();
    });
    expect(screen.getByText(t("ruleForm.editTitle"))).toBeInTheDocument();
    expect(
      (screen.getByLabelText(t("ruleForm.matchValue")) as HTMLInputElement).value,
    ).toBe("example.com");
    expect(screen.getByRole("combobox", { name: t("ruleForm.matcherType") })).toHaveTextContent(
      t("ruleType.domain"),
    );
    expect(screen.getByRole("combobox", { name: t("ruleForm.outbound") })).toHaveTextContent(
      t("ruleForm.blockOption"),
    );

    fireEvent.change(screen.getByLabelText(t("ruleForm.matchValue")), {
      target: { value: "edited.com, second.com" },
    });
    const outbound = screen.getByRole("combobox", { name: t("ruleForm.outbound") });
    const outboundList = await openSelectList(outbound);
    expect(within(outboundList).getByRole("option", { name: "n1" })).toBeInTheDocument();
    fireEvent.click(within(outboundList).getByRole("option", { name: "n1" }));
    screen.getByRole("button", { name: t("ruleForm.save") }).click();

    await waitFor(() => {
      expect(updateCustomRule).toHaveBeenCalledWith("fp-custom", {
        domain: ["edited.com", "second.com"],
        invert: true,
        outbound: "n1",
      });
    });
    expect(setRuleDisabled).not.toHaveBeenCalled();
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });
  });

  it("keeps port matchers numeric when editing", async () => {
    listRules.mockResolvedValue(
      sampleList({
        total: 1,
        items: [
          {
            index: null,
            fingerprint: "fp-port",
            rule: { port: [443], outbound: "direct" },
            custom: true,
            disabled: false,
            rule_type: "port",
          },
        ],
      }),
    );
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("443")).toBeInTheDocument();
    });

    const row = view.getByText("443").closest("[data-slot=item]") as HTMLElement;
    fireEvent.click(within(row).getByRole("button", { name: t("common.edit") }));
    await waitFor(() => {
      expect(screen.getByRole("dialog")).toBeInTheDocument();
    });
    expect(screen.getByRole("combobox", { name: t("ruleForm.matcherType") })).toHaveTextContent(
      t("ruleType.port"),
    );
    expect(
      (screen.getByLabelText(t("ruleForm.matchValue")) as HTMLInputElement).value,
    ).toBe("443");

    fireEvent.change(screen.getByLabelText(t("ruleForm.matchValue")), {
      target: { value: "443, 8443" },
    });
    screen.getByRole("button", { name: t("ruleForm.save") }).click();

    await waitFor(() => {
      expect(updateCustomRule).toHaveBeenCalledWith("fp-port", {
        port: [443, 8443],
        outbound: "direct",
      });
    });
  });

  it("edits rules the form cannot represent as JSON", async () => {
    listRules.mockResolvedValue(
      sampleList({
        total: 4,
        items: [
          ...sampleList().items,
          {
            index: null,
            fingerprint: "fp-json",
            rule: { clash_mode: "global", outbound: "direct" },
            custom: true,
            disabled: false,
            rule_type: "clash_mode",
          },
        ],
      }),
    );
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("global")).toBeInTheDocument();
    });

    const row = view.getByText("global").closest("[data-slot=item]") as HTMLElement;
    fireEvent.click(within(row).getByRole("button", { name: t("common.edit") }));
    await waitFor(() => {
      expect(screen.getByText(t("ruleJson.title"))).toBeInTheDocument();
    });
    const textarea = screen.getByLabelText(
      t("ruleJson.label"),
    ) as HTMLTextAreaElement;
    expect(textarea.value).toContain("clash_mode");

    fireEvent.change(textarea, {
      target: {
        value: JSON.stringify({ clash_mode: "direct", outbound: "block" }),
      },
    });
    screen.getByRole("button", { name: t("ruleForm.save") }).click();

    await waitFor(() => {
      expect(updateCustomRule).toHaveBeenCalledWith("fp-json", {
        clash_mode: "direct",
        outbound: "block",
      });
    });
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });
  });

  it("shows apply warning from rule toggle", async () => {
    setRuleDisabled.mockResolvedValue({
      ok: true,
      disabled: true,
      apply_warning: {
        code: "config.invalid",
        message: "bad outbound",
      },
    });
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });

    const row = view.getByText("youtube.com").closest("[data-slot=item]") as HTMLElement;
    within(row).getByRole("button", { name: t("common.disable") }).click();

    await waitFor(() => {
      expect(screen.getByText(t("rules.savedButApplyFailed", { detail: `${t("error.config.invalid")} (config.invalid)` }))).toBeInTheDocument();
    });
  });

  it("adds a custom rule via interactive form", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: t("rules.addCustom") }));
    await waitFor(() => {
      expect(screen.getByRole("dialog")).toBeInTheDocument();
    });
    expect(screen.getByLabelText(t("ruleForm.matchValue"))).toBeInTheDocument();
    expect(screen.getByRole("combobox", { name: t("ruleForm.outbound") })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: t("ruleForm.add") })).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText(t("ruleForm.matchValue")), {
      target: { value: "x.io, y.io" },
    });
    const outbound = screen.getByRole("combobox", { name: t("ruleForm.outbound") });
    const outboundList = await openSelectList(outbound);
    expect(within(outboundList).getByRole("option", { name: "n1" })).toBeInTheDocument();
    fireEvent.click(within(outboundList).getByRole("option", { name: "n1" }));
    screen.getByRole("button", { name: t("ruleForm.add") }).click();

    await waitFor(() => {
      expect(addCustomRule).toHaveBeenCalledWith({
        domain_suffix: ["x.io", "y.io"],
        outbound: "n1",
      });
    });
    await waitFor(() => {
      expect(screen.queryByLabelText(t("ruleForm.matchValue"))).not.toBeInTheDocument();
    });
  });

  it("lists current nodes/groups as outbound options", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: t("rules.addCustom") }));
    const outbound = screen.getByRole("combobox", { name: t("ruleForm.outbound") });
    const outboundList = await openSelectList(outbound);
    expect(
      within(outboundList).getByRole("option", {
        name: `Proxies${t("ruleForm.strategyGroupSuffix")}`,
      }),
    ).toBeInTheDocument();
    expect(
      within(outboundList).getByRole("option", { name: t("ruleForm.directOption") }),
    ).toBeInTheDocument();
  });

  it("shows boolean matcher as checkbox", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: t("rules.addCustom") }));
    await pickSelectOption(
      screen.getByRole("combobox", { name: t("ruleForm.matcherType") }),
      t("ruleType.ipIsPrivate"),
    );
    const checkbox = screen.getByRole("checkbox", {
      name: t("ruleType.ipIsPrivate"),
    });
    expect(checkbox).toBeInTheDocument();

    screen.getByRole("button", { name: t("ruleForm.add") }).click();
    await waitFor(() => {
      expect(addCustomRule).toHaveBeenCalledWith({
        ip_is_private: true,
        outbound: "direct",
      });
    });
  });

  it("disables the add button for empty matcher value", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: t("rules.addCustom") }));
    const addButton = screen.getByRole("button", {
      name: t("ruleForm.add"),
    }) as HTMLButtonElement;
    expect(addButton.disabled).toBe(true);
    fireEvent.change(screen.getByLabelText(t("ruleForm.matchValue")), {
      target: { value: "x.io" },
    });
    await waitFor(() => {
      expect(
        (screen.getByRole("button", { name: t("ruleForm.add") }) as HTMLButtonElement)
          .disabled,
      ).toBe(false);
    });
    expect(addCustomRule).not.toHaveBeenCalled();
  });

  it("lowercases domain matcher input while typing", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: t("rules.addCustom") }));
    const input = screen.getByLabelText(t("ruleForm.matchValue")) as HTMLInputElement;
    fireEvent.change(input, { target: { value: "BiliVideo.COM" } });
    expect(input.value).toBe("bilivideo.com");

    await pickSelectOption(
      screen.getByRole("combobox", { name: t("ruleForm.matcherType") }),
      t("ruleType.domainRegex"),
    );
    const regexInput = screen.getByLabelText(t("ruleForm.matchValue")) as HTMLInputElement;
    fireEvent.change(regexInput, { target: { value: "[A-Z]+\\.CN$" } });
    expect(regexInput.value).toBe("[A-Z]+\\.CN$");
  });

  it("leaves IME composition text intact and lowercases it on completion", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: t("rules.addCustom") }));
    const input = screen.getByLabelText(t("ruleForm.matchValue")) as HTMLInputElement;
    fireEvent.compositionStart(input);
    // Rewriting the field while the IME owns it makes WebKit re-commit the
    // marked text, so the value must stay untouched until the composition ends.
    fireEvent.change(input, { target: { value: "BiliVideo.COM" }, isComposing: true });
    expect(input.value).toBe("BiliVideo.COM");

    fireEvent.compositionEnd(input);
    expect(input.value).toBe("bilivideo.com");
  });

  it("resets the form after a successful add", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: t("rules.addCustom") }));
    fireEvent.change(screen.getByLabelText(t("ruleForm.matchValue")), {
      target: { value: "x.io" },
    });
    screen.getByRole("button", { name: t("ruleForm.add") }).click();
    await waitFor(() => {
      expect(addCustomRule).toHaveBeenCalledWith({
        domain_suffix: ["x.io"],
        outbound: "direct",
      });
    });
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: t("rules.addCustom") }));
    await waitFor(() => {
      expect(screen.getByRole("dialog")).toBeInTheDocument();
    });
    expect((screen.getByLabelText(t("ruleForm.matchValue")) as HTMLInputElement).value).toBe(
      "",
    );
    expect(
      (screen.getByRole("button", { name: t("ruleForm.add") }) as HTMLButtonElement)
        .disabled,
    ).toBe(true);
  });

  it("removes a custom rule after confirmation", async () => {
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText(INVERTED_CUSTOM)).toBeInTheDocument();
    });

    const row = view.getByText(INVERTED_CUSTOM).closest("[data-slot=item]") as HTMLElement;
    fireEvent.click(within(row).getByRole("button", { name: t("common.delete") }));

    await waitFor(() => {
      expect(screen.getByRole("alertdialog")).toBeInTheDocument();
    });
    fireEvent.click(
      within(screen.getByRole("alertdialog")).getByRole("button", {
        name: t("common.delete"),
      }),
    );

    await waitFor(() => {
      expect(removeCustomRule).toHaveBeenCalledWith("fp-custom");
    });
  });

  it("hides the pager when every rule fits on one page", async () => {
    listRules.mockResolvedValue(
      sampleList({ offset: 0, limit: 100, total: 30 }),
    );
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });
    expect(view.queryByTestId("rules-pager")).toBeNull();
    expect(
      view.queryByRole("button", { name: t("rules.nextPage") }),
    ).toBeNull();
    expect(
      view.queryByRole("button", { name: t("rules.prevPage") }),
    ).toBeNull();
  });

  it("paginates with server-side offset", async () => {
    listRules.mockResolvedValue(
      sampleList({ offset: 0, limit: 100, total: 120 }),
    );
    const { container } = render(<Rules />);
    const view = within(container);
    await waitFor(() => {
      expect(view.getByText("youtube.com")).toBeInTheDocument();
    });
    const pager = view.getByTestId("rules-pager");
    expect(pager).toHaveTextContent(
      t("rules.pageInfo", { page: 1, pages: 2, total: 120 }),
    );

    const viewport = container.querySelector(
      '[data-slot="scroll-area-viewport"]',
    ) as HTMLDivElement;
    Object.defineProperties(viewport, {
      scrollHeight: { configurable: true, value: 1_000 },
      clientHeight: { configurable: true, value: 300 },
      scrollTop: { configurable: true, value: 100, writable: true },
    });
    fireEvent.scroll(viewport);
    expect(pager).toHaveAttribute("data-visible", "false");

    view.getByRole("button", { name: t("rules.nextPage") }).click();
    await waitFor(() => {
      const calls = listRules.mock.calls;
      const call = calls[calls.length - 1]?.[0] as { offset: number };
      expect(call.offset).toBe(100);
    });
  });

  it("hides the rule-set button when the profile uses no rule-sets", async () => {
    render(<Rules />);
    await screen.findByTitle("n1");
    await waitFor(() => expect(getRuleSetStatus).toHaveBeenCalled());
    expect(screen.queryByTestId("rule-sets-button")).toBeNull();
  });

  it("lists rule-set status and updates them on demand", async () => {
    const pending = {
      tag: "geosite-category-ru",
      source: "geo",
      url: "https://raw.githubusercontent.com/SagerNet/sing-geosite/rule-set/geosite-category-ru.srs",
      state: "pending",
      last_error: "offline",
    };
    const cn = {
      tag: "geosite-us",
      source: "download",
      url: "https://example.com/geosite-us.srs",
      state: "downloaded",
      updated_at: 1_790_000_000,
      checked_at: 1_790_000_000,
      items: 9402,
    };
    getRuleSetStatus.mockResolvedValue([cn, pending]);
    refreshRuleSets.mockResolvedValue([
      cn,
      { ...pending, state: "downloaded", last_error: undefined, items: 120, updated_at: 1_790_000_100 },
    ]);
    render(<Rules />);
    const button = await screen.findByTestId("rule-sets-button");
    // The label stays a fixed verb; the not-ready state is the amber tint and
    // the extra line of the accessible name, not a count in the text.
    expect(button.textContent).toBe(t("rules.ruleSetsManage"));
    expect(button).toHaveAttribute(
      "aria-label",
      t("rules.ruleSetsPendingHint", { count: 1 }),
    );
    expect(button.className).toContain("text-warn");

    fireEvent.click(button);
    const dialog = await screen.findByTestId("rule-set-status-dialog");
    const view = within(dialog);
    expect(view.getByText("geosite-category-ru")).toBeTruthy();
    expect(view.getByText(t("ruleSets.state.pending"))).toBeTruthy();
    expect(view.getByText(t("ruleSets.lastError", { detail: "offline" }))).toBeTruthy();

    fireEvent.click(view.getByRole("button", { name: t("ruleSets.refresh") }));
    await waitFor(() => expect(refreshRuleSets).toHaveBeenCalledTimes(1));
    await waitFor(() =>
      expect(view.queryByText(t("ruleSets.state.pending"))).toBeNull(),
    );
    expect(view.getAllByText(t("ruleSets.state.downloaded"))).toHaveLength(2);
    const settled = screen.getByTestId("rule-sets-button");
    expect(settled.textContent).toBe(t("rules.ruleSetsManage"));
    // With nothing pending the visible label is the accessible name and the
    // button goes back to the plain outline treatment.
    expect(settled.getAttribute("aria-label")).toBeNull();
    expect(settled.className).not.toContain("text-warn");
  });

  it("shows the rule-set button as an icon on the phone", async () => {
    phoneShell.value = true;
    getRuleSetStatus.mockResolvedValue([
      { tag: "geosite-us", source: "download", url: "https://e.org/a.srs", state: "pending" },
    ]);
    const { container } = render(<Rules />);
    const view = within(container);
    await view.findByText("youtube.com");

    const toolbar = view.getByTestId("rules-toolbar");
    const button = await within(toolbar).findByTestId("rule-sets-button");
    expect(button.querySelector("svg")).not.toBeNull();
    expect(button).not.toHaveTextContent(t("rules.ruleSetsManage"));
    expect(button).toHaveAttribute(
      "title",
      t("rules.ruleSetsPendingHint", { count: 1 }),
    );
    // The tint keeps a not-ready set visible without widening the toolbar.
    expect(button.className).toContain("text-warn");
  });
});
