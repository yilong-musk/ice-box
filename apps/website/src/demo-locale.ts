// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Live Demo scene for one UI language.
 *
 * The node list is shared, and every node tag carries a flag. The language
 * changes the visitor's own country, the country a flagless name falls back
 * to, and the one connection (and matching rule) that stays on a direct route.
 */
import type { ResolvedLanguage } from "../../desktop/src/lib/language.ts";

export type DemoScene = {
  /** ISO alpha-2 country shown as the visitor's own region. */
  origin: string;
  /** Landing country when a node name has no flag. */
  fallback: string;
  /** Lowercase geoip code for the direct rule. */
  geo: string;
  /** Host of the connection that takes the direct route. */
  localHost: string;
};

export const DEMO_SCENES: Record<ResolvedLanguage, DemoScene> = {
  id: { origin: "ID", fallback: "SG", geo: "id", localHost: "www.example.id" },
  de: { origin: "DE", fallback: "NL", geo: "de", localHost: "www.example.de" },
  en: { origin: "US", fallback: "GB", geo: "us", localHost: "www.example.com" },
  es: { origin: "ES", fallback: "FR", geo: "es", localHost: "www.example.es" },
  fr: { origin: "FR", fallback: "DE", geo: "fr", localHost: "www.example.fr" },
  "pt-BR": { origin: "BR", fallback: "US", geo: "br", localHost: "www.example.com.br" },
  vi: { origin: "VN", fallback: "SG", geo: "vn", localHost: "www.example.vn" },
  tr: { origin: "TR", fallback: "DE", geo: "tr", localHost: "www.example.com.tr" },
  ru: { origin: "RU", fallback: "DE", geo: "ru", localHost: "www.example.ru" },
  uk: { origin: "UA", fallback: "PL", geo: "ua", localHost: "www.example.ua" },
  ar: { origin: "SA", fallback: "AE", geo: "sa", localHost: "www.example.sa" },
  fa: { origin: "IR", fallback: "TR", geo: "ir", localHost: "www.example.ir" },
  ja: { origin: "JP", fallback: "US", geo: "jp", localHost: "www.example.jp" },
  ko: { origin: "KR", fallback: "JP", geo: "kr", localHost: "www.example.kr" },
  zh: { origin: "CN", fallback: "HK", geo: "cn", localHost: "www.example.cn" },
  "zh-TW": { origin: "TW", fallback: "JP", geo: "tw", localHost: "www.example.tw" },
};

/** Country code from a flag emoji, or null when the name has none. */
function flagCountry(name: string): string | null {
  const flag = [...name].filter((ch) => {
    const cp = ch.codePointAt(0) ?? 0;
    return cp >= 0x1f1e6 && cp <= 0x1f1ff;
  });
  if (flag.length < 2) return null;
  return flag
    .slice(0, 2)
    .map((ch) => String.fromCharCode((ch.codePointAt(0) ?? 0) - 0x1f1e6 + 65))
    .join("");
}

/** Landing country for a node name in this demo language. */
export function demoLandingCountry(name: string, language: ResolvedLanguage): string {
  return flagCountry(name) ?? DEMO_SCENES[language].fallback;
}

/** Rule text for the connection that stays direct in this language. */
export function demoDirectRule(language: ResolvedLanguage): string {
  return `geoip=${DEMO_SCENES[language].geo} => route(direct)`;
}
