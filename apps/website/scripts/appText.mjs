// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Labels the app UI shows in a given language, read from the shipped locale
 * files.
 *
 * The screenshot and smoke scripts find controls by their visible label, so
 * they take that label from the same dictionary the app renders instead of
 * repeating a translation. A reworded locale then updates the scripts with it
 * instead of silently breaking a capture.
 */
import { en } from "../../desktop/src/lib/locales/en.ts";
import { zh } from "../../desktop/src/lib/locales/zh.ts";
import { zhTw } from "../../desktop/src/lib/locales/zh-TW.ts";
import { ru } from "../../desktop/src/lib/locales/ru.ts";
import { ja } from "../../desktop/src/lib/locales/ja.ts";
import { fa } from "../../desktop/src/lib/locales/fa.ts";
import { ar } from "../../desktop/src/lib/locales/ar.ts";
import { ko } from "../../desktop/src/lib/locales/ko.ts";
import { tr } from "../../desktop/src/lib/locales/tr.ts";
import { vi } from "../../desktop/src/lib/locales/vi.ts";
import { id } from "../../desktop/src/lib/locales/id.ts";
import { es } from "../../desktop/src/lib/locales/es.ts";
import { de } from "../../desktop/src/lib/locales/de.ts";
import { fr } from "../../desktop/src/lib/locales/fr.ts";
import { ptBr } from "../../desktop/src/lib/locales/pt-BR.ts";
import { uk } from "../../desktop/src/lib/locales/uk.ts";

const appLocales = {
  en,
  zh,
  "zh-TW": zhTw,
  ru,
  ja,
  fa,
  ar,
  ko,
  tr,
  vi,
  id,
  es,
  de,
  fr,
  "pt-BR": ptBr,
  uk,
};

/** Label `key` as the app renders it in `language`. */
export function appText(language, key) {
  return appLocales[language][key];
}
