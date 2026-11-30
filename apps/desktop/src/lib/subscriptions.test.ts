// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";
import type { ClassifiedProviderLine, ProviderInfoRole } from "../api/client";
import { persistLanguagePreference, t } from "./i18n";
import {
  extractApplyWarning,
  formatApplyWarning,
  isInsecureSubscriptionUrl,
  subscriptionTrafficView,
  trafficTone,
} from "./subscriptions";

function line(
  text: string,
  role: ProviderInfoRole,
  longTerm = false,
): ClassifiedProviderLine {
  return { text, role, long_term: longTerm };
}

describe("isInsecureSubscriptionUrl", () => {
  it("flags http URLs", () => {
    expect(isInsecureSubscriptionUrl("http://example.com/sub")).toBe(true);
  });

  it("allows https URLs", () => {
    expect(isInsecureSubscriptionUrl("https://example.com/sub")).toBe(false);
  });
});

describe("apply warning helpers", () => {
  it("extracts apply_warning from mutation payload", () => {
    const w = extractApplyWarning({
      id: "x",
      apply_warning: { code: "core.invalid_state", message: "reload failed" },
    });
    expect(w).toEqual({ code: "core.invalid_state", message: "reload failed" });
    expect(formatApplyWarning(w!)).toBe(
      `${t("error.core.invalid_state")} (core.invalid_state): reload failed`,
    );
  });

  it("returns null when no warning", () => {
    expect(extractApplyWarning({ id: "x" })).toBeNull();
  });
});

describe("trafficTone", () => {
  it.each([
    [0, "ok"],
    [0.79, "ok"],
    [0.8, "warn"],
    [0.94, "warn"],
    [0.95, "bad"],
    [1, "bad"],
  ] as const)("bands a %s share as %s", (ratio, tone) => {
    expect(trafficTone(ratio)).toBe(tone);
  });
});

describe("subscriptionTrafficView", () => {
  const now = new Date(2026, 8, 1, 12, 0, 0).getTime();

  /** `Traffic: 10 GB | 100 GB` / `Expire: 2026-09-26`. */
  it("parses used / total and a dated expiry out of the proxy list", () => {
    const view = subscriptionTrafficView(null, [
      line("Traffic: 10 GB | 100 GB", "quota"),
      line("Expire: 2026-09-26", "expiry"),
    ], now);
    expect(view?.usage).toBe(
      t("subs.trafficUsedTotal", {
        used: "10GB",
        total: "100GB",
      }),
    );
    expect(view?.expiry).toBe(t("subs.trafficExpire", { date: "Sep 26, 2026" }));
    expect(view?.ratio).toBeCloseTo(10 / 100);
  });

  /**
   * Counters in the header, provider-worded usage / expiry entries in the body
   * (Chinese labels here; any supported provider language is classified).
   */
  it("merges header counters with a remaining-only entry and a long-term expiry", () => {
    const view = subscriptionTrafficView(
      {
        upload: 7_118_713,
        download: 383_477_544,
        total: 1_099_511_627_776,
        expire: null,
      },
      [
        line("剩余流量：99 GB", "remaining"),
        line("套餐到期：长期有效", "expiry", true),
      ],
      now,
    );
    expect(view?.usage).toBe(
      t("subs.trafficUsedTotal", {
        used: "372.5MB",
        total: "1TB",
      }),
    );
    expect(view?.expiry).toBe(t("subs.trafficNeverExpires"));
  });

  it("falls back to the side the provider reports alone", () => {
    const remainingOnly = subscriptionTrafficView(
      null,
      [line("剩余流量：99 GB", "remaining")],
      now,
    );
    expect(remainingOnly?.usage).toBe(
      t("subs.trafficRemaining", { remaining: "99GB" }),
    );
    const totalOnly = subscriptionTrafficView(null, [line("套餐流量：100 GB", "quota")], now);
    expect(totalOnly?.usage).toBe(t("subs.trafficTotal", { total: "100GB" }));
    expect(totalOnly?.expiry).toBeNull();
    // One-sided figures have no ratio, so no bar is drawn.
    expect(remainingOnly?.ratio).toBeNull();
    expect(totalOnly?.ratio).toBeNull();
  });

  it("marks a past expiry", () => {
    const view = subscriptionTrafficView(
      null,
      [
        line("Traffic: 1 GB | 100 GB", "quota"),
        line("Expire: 2026-01-01", "expiry"),
      ],
      now,
    );
    expect(view?.expiry).toBe(t("subs.trafficExpired", { date: "Jan 1, 2026" }));
  });

  it("reports an overshoot past the provider's own quota", () => {
    const view = subscriptionTrafficView(
      { upload: 10, download: 0, total: 5 },
      null,
      now,
    );
    expect(view?.usage).toBe(
      t("subs.trafficUsedTotal", {
        used: "10B",
        total: "5B",
      }),
    );
  });

  it("reads the second amount of a used-labelled entry as the total", () => {
    const view = subscriptionTrafficView(null, [line("Used: 10 GB | 100 GB", "used")], now);
    expect(view?.usage).toBe(
      t("subs.trafficUsedTotal", {
        used: "10GB",
        total: "100GB",
      }),
    );
  });

  it("derives usage from the entries when the header only reports a quota", () => {
    const view = subscriptionTrafficView(
      { upload: 0, download: 0, total: 500 * 1024 ** 3, expire: null },
      [line("剩余流量：499 GB", "remaining")],
      now,
    );
    expect(view?.usage).toBe(
      t("subs.trafficUsedTotal", {
        used: "1GB",
        total: "500GB",
      }),
    );
  });

  it("ignores entries it cannot read", () => {
    expect(
      subscriptionTrafficView(null, [line("距离下次重置剩余：19 天", "remaining")], now),
    ).toBeNull();
    expect(subscriptionTrafficView(null, [], now)).toBeNull();
  });

  it("renders a classified line in the app language", () => {
    persistLanguagePreference("ja");
    expect(
      subscriptionTrafficView(null, [line("Остаток трафика: 10 GB", "remaining")], now)
        ?.usage,
    ).toBe("残り 10GB");
    expect(
      subscriptionTrafficView(
        null,
        [
          line("Traffic: 10 GB | 100 GB", "quota"),
          line("Expire: 2026-09-26", "expiry"),
        ],
        now,
      ),
    ).toEqual({
      usage: "10GB/100GB",
      expiry: "期限 2026/09/26",
      ratio: 10 / 100,
    });

    persistLanguagePreference("en");
    expect(
      subscriptionTrafficView(null, [line("Остаток трафика: 10 GB", "remaining")], now)
        ?.usage,
    ).toBe("10GB left");
    expect(
      subscriptionTrafficView(null, [line("有効期限：2026-09-26", "expiry")], now)?.expiry,
    ).toBe("Expires Sep 26, 2026");
    expect(
      subscriptionTrafficView(null, [line("套餐到期：长期有效", "expiry", true)], now)
        ?.expiry,
    ).toBe(t("subs.trafficNeverExpires"));
    expect(
      subscriptionTrafficView(null, [line("过期：非永久", "expiry")], now),
    ).toBeNull();
    expect(
      subscriptionTrafficView(null, [line("Expire: not unlimited", "expiry")], now),
    ).toBeNull();
  });
});
