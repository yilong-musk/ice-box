// SPDX-License-Identifier: GPL-3.0-or-later

import { formatLocale } from "./i18n";
import { byteUnits } from "./units";

/** Decimal separator and fraction digits of the active UI language. */
function numberFormat(
  minimumFractionDigits: number,
  maximumFractionDigits: number,
): Intl.NumberFormat {
  return new Intl.NumberFormat(formatLocale(), {
    minimumFractionDigits,
    maximumFractionDigits,
    useGrouping: false,
  });
}

/** Byte totals as `512 B`, `1.5 KB`, `12.34 MB`, `1.20 GB`, `1.20 TB`. The
 * decimal separator and the unit symbol follow the UI language. */
export function formatBytes(bytes: number): string {
  const [b, kb, mb, gb, tb, pb] = byteUnits();
  if (!Number.isFinite(bytes) || bytes <= 0) return `0 ${b}`;
  if (bytes < 1024) return `${Math.round(bytes)} ${b}`;
  if (bytes < 1024 ** 2) return `${numberFormat(1, 1).format(bytes / 1024)} ${kb}`;
  if (bytes < 1024 ** 3)
    return `${numberFormat(2, 2).format(bytes / 1024 ** 2)} ${mb}`;
  if (bytes < 1024 ** 4)
    return `${numberFormat(2, 2).format(bytes / 1024 ** 3)} ${gb}`;
  if (bytes < 1024 ** 5)
    return `${numberFormat(2, 2).format(bytes / 1024 ** 4)} ${tb}`;
  return `${numberFormat(2, 2).format(bytes / 1024 ** 5)} ${pb}`;
}

/** Rates in the same units as {@link formatBytes}: `512 B/s`, `2.0 KB/s`. */
export function formatRate(bytesPerSec: number): string {
  return `${formatBytes(bytesPerSec)}/s`;
}

/**
 * Subscription quotas as `372.5MB` / `11.84GB` / `1TB`: compact, with trailing
 * zeros trimmed and units up to PB, to fit the subscription card. The decimal
 * separator and the unit symbol follow the UI language.
 */
export function formatQuota(bytes: number): string {
  const units = byteUnits();
  if (!Number.isFinite(bytes) || bytes <= 0) return `0${units[0]}`;
  if (bytes < 1024) return `${Math.round(bytes)}${units[0]}`;
  let value = bytes / 1024;
  let unit = 1;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${numberFormat(0, 2).format(value)}${units[unit]}`;
}
