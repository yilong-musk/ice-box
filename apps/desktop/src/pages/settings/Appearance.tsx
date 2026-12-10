// SPDX-License-Identifier: GPL-3.0-or-later

import { GlassSelect } from "@/components/liquid-glass/glass-select";
import {
  LANGUAGE_LABELS,
  SUPPORTED_LANGUAGES,
  isLanguagePreference,
  t,
  type LanguagePreference,
  type MessageKey,
} from "../../lib/i18n";
import type { TrayDisplayMode } from "../../api/client";
import type { ThemePreference } from "../../lib/theme";
import { SettingsRow, SettingsSection } from "./SettingsLayout";

const APPEARANCE_OPTIONS = [
  ["system", "settings.appearance.system"],
  ["light", "settings.appearance.light"],
  ["dark", "settings.appearance.dark"],
] as const satisfies ReadonlyArray<readonly [ThemePreference, MessageKey]>;

/** macOS only: what the menu-bar item draws. The Rust tray watchdog reads the
 * persisted value every second, so a pick lands on the bar without further IPC. */
const TRAY_MODES = [
  ["icon_and_speed", "settings.trayIconAndSpeed"],
  ["icon", "settings.trayIconOnly"],
  ["speed", "settings.traySpeedOnly"],
] as const satisfies ReadonlyArray<readonly [TrayDisplayMode, MessageKey]>;

export function AppearanceCard({
  themePreference,
  setThemePreference,
  language,
  trayMode,
  busy,
  loaded,
  onLanguageChange,
  onTrayModeChange,
}: {
  themePreference: ThemePreference;
  setThemePreference: (value: ThemePreference) => void;
  language: LanguagePreference;
  /** macOS only; `null` hides the row (`settings.tray` is not a Windows concept). */
  trayMode: TrayDisplayMode | null;
  busy: boolean;
  loaded: boolean;
  onLanguageChange: (value: LanguagePreference) => void;
  onTrayModeChange: (value: TrayDisplayMode) => void;
}) {
  return (
    <SettingsSection title={t("settings.appearance")}>
      <SettingsRow label={t("settings.language")}>
        <GlassSelect
          label={t("settings.language")}
          labelHidden
          className="w-40 shrink-0"
          value={language}
          disabled={busy || !loaded}
          onValueChange={(value) => {
            if (value && isLanguagePreference(value)) {
              onLanguageChange(value);
            }
          }}
          options={[
            { value: "system", label: t("settings.language.system") },
            ...SUPPORTED_LANGUAGES.map((code) => ({
              value: code,
              label: LANGUAGE_LABELS[code],
            })),
          ]}
        />
      </SettingsRow>
      <SettingsRow label={t("settings.theme")}>
        <GlassSelect
          label={t("settings.theme")}
          labelHidden
          className="w-40 shrink-0"
          value={themePreference}
          onValueChange={(value) => {
            if (value === "system" || value === "light" || value === "dark") {
              setThemePreference(value);
            }
          }}
          options={APPEARANCE_OPTIONS.map(([value, labelKey]) => ({
            value,
            label: t(labelKey),
          }))}
        />
      </SettingsRow>
      {trayMode !== null && (
        <SettingsRow label={t("settings.tray")}>
          <GlassSelect
            label={t("settings.tray")}
            labelHidden
            className="w-40 shrink-0"
            value={trayMode}
            disabled={busy || !loaded}
            onValueChange={(value) => {
              if (
                value === "icon_and_speed" ||
                value === "icon" ||
                value === "speed"
              ) {
                onTrayModeChange(value);
              }
            }}
            options={TRAY_MODES.map(([value, labelKey]) => ({
              value,
              label: t(labelKey),
            }))}
          />
        </SettingsRow>
      )}
    </SettingsSection>
  );
}
