// SPDX-License-Identifier: GPL-3.0-or-later

import { activeLanguage } from "./i18n";
import type { ResolvedLanguage } from "./language";

/**
 * Short unit symbols per UI language.
 *
 * `Intl`'s `style: "unit"` set describes the decimal SI units (`kB` is 1000
 * bytes) and does not inflect `byte`, so a table of binary symbols is the only
 * way to keep `1024`-based figures honest. Latency and duration symbols are
 * short forms chosen to stay compact in tables; Latin forms are the local
 * convention in most languages.
 */

/** `[B, KB, MB, GB, TB, PB]`, powers of 1024. */
export const BYTE_UNITS: Record<
  ResolvedLanguage,
  readonly [string, string, string, string, string, string]
> = {
  id: ["B", "KB", "MB", "GB", "TB", "PB"],
  de: ["B", "KB", "MB", "GB", "TB", "PB"],
  en: ["B", "KB", "MB", "GB", "TB", "PB"],
  es: ["B", "KB", "MB", "GB", "TB", "PB"],
  fr: ["o", "Ko", "Mo", "Go", "To", "Po"],
  "pt-BR": ["B", "KB", "MB", "GB", "TB", "PB"],
  vi: ["B", "KB", "MB", "GB", "TB", "PB"],
  tr: ["B", "KB", "MB", "GB", "TB", "PB"],
  ru: ["Б", "КБ", "МБ", "ГБ", "ТБ", "ПБ"],
  uk: ["Б", "КБ", "МБ", "ГБ", "ТБ", "ПБ"],
  ar: ["بايت", "ك.ب", "م.ب", "غ.ب", "ت.ب", "ب.ب"],
  fa: ["ب", "ک‌ب", "م‌ب", "گ‌ب", "ت‌ب", "پ‌ب"],
  ja: ["B", "KB", "MB", "GB", "TB", "PB"],
  ko: ["B", "KB", "MB", "GB", "TB", "PB"],
  zh: ["B", "KB", "MB", "GB", "TB", "PB"],
  "zh-TW": ["B", "KB", "MB", "GB", "TB", "PB"],
};

/** Memory is reported in one unit only, so only its symbol is localized. */
export const MEMORY_UNIT: Record<ResolvedLanguage, string> = {
  id: "MB",
  de: "MB",
  en: "MB",
  es: "MB",
  fr: "Mo",
  "pt-BR": "MB",
  vi: "MB",
  tr: "MB",
  ru: "МБ",
  uk: "МБ",
  ar: "م.ب",
  fa: "م‌ب",
  ja: "MB",
  ko: "MB",
  zh: "MB",
  "zh-TW": "MB",
};

/** Latency, in the compact form a table cell can hold. */
export const LATENCY_UNIT: Record<ResolvedLanguage, string> = {
  id: "ms",
  de: "ms",
  en: "ms",
  es: "ms",
  fr: "ms",
  "pt-BR": "ms",
  vi: "ms",
  tr: "ms",
  ru: "мс",
  uk: "мс",
  ar: "م.ث",
  fa: "م‌ث",
  ja: "ミリ秒",
  ko: "밀리초",
  zh: "毫秒",
  "zh-TW": "毫秒",
};

/** Elapsed-time symbols: seconds, minutes, hours, days. */
export const DURATION_UNITS: Record<
  ResolvedLanguage,
  readonly [string, string, string, string]
> = {
  id: ["dtk", "mnt", "jm", "hr"],
  de: ["s", "Min", "Std", "T"],
  en: ["s", "m", "h", "d"],
  es: ["s", "min", "h", "d"],
  fr: ["s", "min", "h", "j"],
  "pt-BR": ["s", "min", "h", "d"],
  vi: ["giây", "phút", "giờ", "ngày"],
  tr: ["sn", "dk", "sa", "gün"],
  ru: ["с", "мин", "ч", "д"],
  uk: ["с", "хв", "год", "д"],
  ar: ["ث", "د", "س", "ي"],
  fa: ["ث", "د", "س", "ر"],
  ja: ["秒", "分", "時間", "日"],
  ko: ["초", "분", "시간", "일"],
  zh: ["秒", "分", "小时", "天"],
  "zh-TW": ["秒", "分", "小時", "天"],
};

/** Byte unit symbols for the active language. */
export function byteUnits(): readonly [string, string, string, string, string, string] {
  return BYTE_UNITS[activeLanguage()];
}

/** Memory unit symbol for the active language. */
export function memoryUnit(): string {
  return MEMORY_UNIT[activeLanguage()];
}

/** Latency symbol for the active language. */
export function latencyUnit(): string {
  return LATENCY_UNIT[activeLanguage()];
}

/** Elapsed-time symbols `[s, m, h, d]` for the active language. */
export function durationUnits(): readonly [string, string, string, string] {
  return DURATION_UNITS[activeLanguage()];
}
