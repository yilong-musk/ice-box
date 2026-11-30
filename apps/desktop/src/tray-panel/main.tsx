// SPDX-License-Identifier: GPL-3.0-or-later

import React from "react";
import ReactDOM from "react-dom/client";
import "../index.css";
import "./tray-panel.css";
import { applyFlagEmojiPolyfill } from "../lib/flagEmoji";
import { applyStoredLanguage } from "../lib/i18n";
import { applyStoredTheme } from "../lib/theme";
import flagFontUrl from "country-flag-emoji-polyfill/dist/TwemojiCountryFlags.woff2?url";
import { TrayPanel } from "./TrayPanel";

applyStoredTheme();
// The panel renders the same labels as the app, so its document carries the
// same `lang` / `dir`; without this the static `zh-CN` in tray-panel.html
// would win and RTL languages would render left-to-right.
applyStoredLanguage();
applyFlagEmojiPolyfill(flagFontUrl);

window.addEventListener("contextmenu", (event) => {
  event.preventDefault();
});

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <TrayPanel />
  </React.StrictMode>,
);
