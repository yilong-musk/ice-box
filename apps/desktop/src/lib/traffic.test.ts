// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it } from "vitest";
import { persistLanguagePreference } from "./i18n";
import { formatBytes, formatQuota, formatRate } from "./traffic";
import { formatMemory } from "./memory";
import { formatDuration } from "./connections";
import { formatDelay } from "./nodes";

afterEach(() => {
  persistLanguagePreference("en");
});

describe("formatBytes", () => {
  it("formats byte totals by magnitude", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(5 * 1024 ** 2)).toBe("5.00 MB");
    expect(formatBytes(1.2 * 1024 ** 3)).toBe("1.20 GB");
    expect(formatBytes(1.2 * 1024 ** 4)).toBe("1.20 TB");
    expect(formatBytes(1.5 * 1024 ** 5)).toBe("1.50 PB");
    // Just under a terabyte: the threshold rounds instead of printing 1024.00.
    expect(formatBytes(1024 ** 4)).toBe("1.00 TB");
  });

  it("follows the UI language's separator and unit symbols", () => {
    persistLanguagePreference("de");
    expect(formatBytes(1536)).toBe("1,5 KB");
    persistLanguagePreference("fr");
    expect(formatBytes(1536)).toBe("1,5 Ko");
    expect(formatBytes(1.2 * 1024 ** 3)).toBe("1,20 Go");
    persistLanguagePreference("ru");
    expect(formatBytes(5 * 1024 ** 2)).toBe("5,00 МБ");
    persistLanguagePreference("zh");
    expect(formatBytes(1536)).toBe("1.5 KB");
  });
});

describe("formatRate", () => {
  it("formats bytes per second", () => {
    expect(formatRate(512)).toBe("512 B/s");
    expect(formatRate(2048)).toBe("2.0 KB/s");
    expect(formatRate(5 * 1024 * 1024)).toBe("5.00 MB/s");
    expect(formatRate(2 * 1024 ** 3)).toBe("2.00 GB/s");
  });
});

describe("formatQuota", () => {
  it("scales byte counts to binary units without a space", () => {
    expect(formatQuota(0)).toBe("0B");
    expect(formatQuota(512)).toBe("512B");
    expect(formatQuota(390_596_257)).toBe("372.5MB");
    expect(formatQuota(11.84 * 1024 ** 3)).toBe("11.84GB");
    expect(formatQuota(150 * 1024 ** 3)).toBe("150GB");
    expect(formatQuota(1024 ** 4)).toBe("1TB");
    expect(formatQuota(1024 ** 5)).toBe("1PB");
  });

  it("rejects negative and non-finite counts", () => {
    expect(formatQuota(-1)).toBe("0B");
    expect(formatQuota(Number.NaN)).toBe("0B");
  });

  it("follows the UI language", () => {
    persistLanguagePreference("fr");
    expect(formatQuota(11.84 * 1024 ** 3)).toBe("11,84Go");
    persistLanguagePreference("ru");
    expect(formatQuota(11.84 * 1024 ** 3)).toBe("11,84ГБ");
  });
});

describe("memory, latency, and duration units", () => {
  it("uses the UI language's unit symbols", () => {
    expect(formatMemory(52 * 1024 ** 2)).toBe("52 MB");
    expect(formatDelay(42)).toBe("42 ms");
    expect(formatDuration(185_000)).toBe("3m 05s");

    persistLanguagePreference("fr");
    expect(formatMemory(52 * 1024 ** 2)).toBe("52 Mo");
    expect(formatDuration(185_000)).toBe("3min 05s");

    persistLanguagePreference("ru");
    expect(formatMemory(52 * 1024 ** 2)).toBe("52 МБ");
    expect(formatDelay(42)).toBe("42 мс");

    persistLanguagePreference("zh");
    expect(formatDelay(42)).toBe("42 毫秒");
    expect(formatDuration(3_720_000)).toBe("1小时 02分");
  });
});
