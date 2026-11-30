// SPDX-License-Identifier: GPL-3.0-or-later

import {
  formatInvokeError,
  type ClassifiedProviderLine,
  type SubscriptionUserInfo,
} from "../api/client";
import { formatLocale, t } from "./i18n";
import type { Tone } from "./tone";
import { formatQuota } from "./traffic";

export type ApplyWarning = {
  code: string;
  message: string;
};

export function formatApplyWarning(w: ApplyWarning): string {
  return formatInvokeError(w);
}

export function extractApplyWarning(payload: unknown): ApplyWarning | null {
  if (!payload || typeof payload !== "object") return null;
  const w = (payload as { apply_warning?: ApplyWarning }).apply_warning;
  if (!w || typeof w.code !== "string" || typeof w.message !== "string") {
    return null;
  }
  return w;
}

/** True when URL uses plain http (not https). */
export function isInsecureSubscriptionUrl(url: string): boolean {
  const trimmed = url.trim().toLowerCase();
  return trimmed.startsWith("http://") && !trimmed.startsWith("https://");
}

export type SubscriptionTrafficView = {
  /** `10GB/100GB`, or a single-sided fallback when only one side is known. */
  usage: string | null;
  /** Localized expiry sentence (`subs.trafficExpire`, `subs.trafficExpired`,
   * or `subs.trafficNeverExpires`); `null` when unknown. */
  expiry: string | null;
  /** Used share of the quota, 0–1 (capped at 1); `null` unless both used and
   * total are known, so the list can wash the row by how much remains. */
  ratio: number | null;
};

/** Wash colour by used share: under 80% green, 80–94% yellow, 95%+ red. */
export function trafficTone(ratio: number): Tone {
  if (ratio < 0.8) return "ok";
  if (ratio < 0.95) return "warn";
  return "bad";
}

/**
 * One subscription's usage and expiry, normalized from both shapes a provider
 * publishes: the `subscription-userinfo` counters and the info entries embedded
 * in the proxy list. The core classifies each line; the app language only
 * chooses the sentence. Values are re-rendered as `<used>/<total>` plus an
 * expiry, and remaining quota is a row wash rather than a separate bar.
 *
 * `null` when neither side can be determined.
 */
export function subscriptionTrafficView(
  userinfo: SubscriptionUserInfo | null | undefined,
  providerLines: readonly ClassifiedProviderLine[] | null | undefined,
  now: number = Date.now(),
): SubscriptionTrafficView | null {
  const lines = providerLines ?? [];
  const body = parseProviderTraffic(lines);
  const bodyReported =
    body.used !== null || body.total !== null || body.remaining !== null;

  const headerCounters = userinfo
    ? (userinfo.upload ?? 0) + (userinfo.download ?? 0)
    : 0;
  const headerTotal =
    userinfo && (userinfo.total ?? 0) > 0 ? (userinfo.total ?? 0) : null;
  // A panel that reports a quota without usage counters sends `upload=0;
  // download=0`, which is indistinguishable from a real zero; when the list
  // entries carry amounts, derive the used side from them instead of a bare 0.
  const headerUsed =
    headerCounters > 0 || (headerTotal !== null && !bodyReported)
      ? headerCounters
      : null;

  let used = body.used ?? headerUsed;
  let total = body.total ?? headerTotal;
  const remaining =
    body.remaining ??
    (used !== null && total !== null ? Math.max(0, total - used) : null);
  if (total === null && used !== null && remaining !== null) {
    total = used + remaining;
  }
  if (used === null && total !== null && remaining !== null) {
    used = Math.max(0, total - remaining);
  }

  const usage = formatUsage(used, total, remaining);
  const expiry = formatExpiry(userinfo, lines, now);
  if (!usage && !expiry.text) return null;
  const ratio =
    used !== null && total !== null && total > 0 ? Math.min(1, used / total) : null;
  return { usage, expiry: expiry.text, ratio };
}

/** Tokens like `10 GB`, `99GB`, `1TiB`; a unit is required so
 * percentages (`7.9%`) and dates (`2026-09-26`) are never read as amounts.
 * `字节` is the Chinese byte unit as providers write it in their own panels. */
const AMOUNT_RE = /(\d+(?:\.\d+)?)\s*(pib|tib|gib|mib|kib|pb|tb|gb|mb|kb|b|字节)/gi;

const BYTES_PER_UNIT: Record<string, number> = {
  b: 1,
  字节: 1,
  kb: 1024,
  mb: 1024 ** 2,
  gb: 1024 ** 3,
  tb: 1024 ** 4,
  pb: 1024 ** 5,
  kib: 1024,
  mib: 1024 ** 2,
  gib: 1024 ** 3,
  tib: 1024 ** 4,
  pib: 1024 ** 5,
};

type ProviderTraffic = {
  used: number | null;
  total: number | null;
  remaining: number | null;
};

const EMPTY_TRAFFIC: ProviderTraffic = { used: null, total: null, remaining: null };

/** `label: value` entries; the label decides what the amounts mean. */
function splitProviderLine(line: string): { label: string; value: string } {
  const separator = line.search(/[:：|｜]/);
  if (separator < 0) return { label: line.trim(), value: "" };
  return {
    label: line.slice(0, separator).trim(),
    value: line.slice(separator + 1).trim(),
  };
}

function scanAmounts(text: string): number[] {
  const amounts: number[] = [];
  for (const match of text.matchAll(AMOUNT_RE)) {
    const value = Number(match[1]);
    const multiplier = BYTES_PER_UNIT[match[2].toLowerCase()];
    if (Number.isFinite(value) && multiplier !== undefined) {
      amounts.push(value * multiplier);
    }
  }
  return amounts;
}

/** Read used / total / remaining out of the embedded usage entries.
 * Expiry lines are left for `formatExpiry`. */
function parseProviderTraffic(lines: readonly ClassifiedProviderLine[]): ProviderTraffic {
  let traffic = EMPTY_TRAFFIC;
  for (const line of lines) {
    if (line.role === "expiry" || line.role === "meta") continue;
    const { value } = splitProviderLine(line.text);
    const amounts = scanAmounts(value);
    if (amounts.length === 0) continue;
    if (line.role === "remaining") {
      traffic = { ...traffic, remaining: traffic.remaining ?? amounts[0] };
    } else if (line.role === "used") {
      // Some panels put both sides behind a used-style label
      // (`Used: 1 GB | 10 GB`).
      traffic = {
        ...traffic,
        used: traffic.used ?? amounts[0],
        total: traffic.total ?? amounts[1] ?? null,
      };
    } else if (amounts.length >= 2) {
      traffic = {
        ...traffic,
        used: traffic.used ?? amounts[0],
        total: traffic.total ?? amounts[1],
      };
    } else {
      traffic = { ...traffic, total: traffic.total ?? amounts[0] };
    }
  }
  return traffic;
}

function formatUsage(
  used: number | null,
  total: number | null,
  remaining: number | null,
): string | null {
  if (used !== null && total !== null && total > 0) {
    return t("subs.trafficUsedTotal", {
      used: formatQuota(used),
      total: formatQuota(total),
    });
  }
  if (used !== null) return t("subs.trafficUsed", { used: formatQuota(used) });
  if (remaining !== null) {
    return t("subs.trafficRemaining", { remaining: formatQuota(remaining) });
  }
  if (total !== null) return t("subs.trafficTotal", { total: formatQuota(total) });
  return null;
}

function formatExpiry(
  userinfo: SubscriptionUserInfo | null | undefined,
  lines: readonly ClassifiedProviderLine[],
  now: number,
): { text: string | null; expired: boolean } {
  const headerExpire = userinfo?.expire ?? null;
  if (headerExpire !== null) {
    const expired = headerExpire * 1000 < now;
    return {
      text: t(expired ? "subs.trafficExpired" : "subs.trafficExpire", {
        date: formatExpiryDate(headerExpire),
      }),
      expired,
    };
  }

  let never = false;
  for (const line of lines) {
    if (line.role !== "expiry") continue;
    const { value } = splitProviderLine(line.text);
    const date = parseDateText(value);
    if (date) {
      const expired = date < expirySortKey(now / 1000);
      return {
        text: t(expired ? "subs.trafficExpired" : "subs.trafficExpire", {
          date: formatParsedDate(date),
        }),
        expired,
      };
    }
    never ||= line.long_term;
  }
  if (never) return { text: t("subs.trafficNeverExpires"), expired: false };
  return { text: null, expired: false };
}

/** `2026-09-26` inside the provider's expiry text, in any common spelling
 * (ISO-like separators, or the Chinese 年月日 form providers publish). */
function parseDateText(text: string): string | null {
  const separated = text.match(/(\d{4})[-/.](\d{1,2})[-/.](\d{1,2})/);
  if (separated) {
    return `${separated[1]}-${pad(Number(separated[2]))}-${pad(Number(separated[3]))}`;
  }
  const chinese = text.match(/(\d{4})\s*年\s*(\d{1,2})\s*月\s*(\d{1,2})\s*日/);
  if (chinese) {
    return `${chinese[1]}-${pad(Number(chinese[2]))}-${pad(Number(chinese[3]))}`;
  }
  return null;
}

function pad(value: number): string {
  return String(value).padStart(2, "0");
}

/** `YYYY-MM-DD` in local time, used only to compare two dates. */
function expirySortKey(unixSeconds: number): string {
  const date = new Date(unixSeconds * 1000);
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

/** Expiry shown to the reader, in the UI language's own date order. */
function formatExpiryDate(unixSeconds: number): string {
  return formatLocalDate(new Date(unixSeconds * 1000));
}

/** `YYYY-MM-DD` from a provider line, rendered in the UI language's order. */
function formatParsedDate(isoDate: string): string {
  const [year, month, day] = isoDate.split("-").map(Number);
  return formatLocalDate(new Date(year, month - 1, day));
}

function formatLocalDate(date: Date): string {
  return new Intl.DateTimeFormat(formatLocale(), {
    dateStyle: "medium",
  }).format(date);
}
