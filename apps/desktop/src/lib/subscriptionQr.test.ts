// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { subscriptionFromQr } from "./subscriptionQr";

describe("subscriptionFromQr", () => {
  it("accepts an http(s) subscription link", () => {
    expect(subscriptionFromQr("  https://example.com/sub?token=a  ")).toEqual({
      kind: "url",
      url: "https://example.com/sub?token=a",
    });
    expect(subscriptionFromQr('"http://example.com/sub"')).toEqual({
      kind: "url",
      url: "http://example.com/sub",
    });
  });

  it("unwraps client install links, including a base64 url parameter", () => {
    expect(
      subscriptionFromQr(
        "clash://install-config?url=https%3A%2F%2Fexample.com%2Fsub&name=Home%20LAN",
      ),
    ).toEqual({
      kind: "url",
      url: "https://example.com/sub",
      name: "Home LAN",
    });
    expect(
      subscriptionFromQr(
        "sing-box://import-remote-profile?url=aHR0cHM6Ly9leGFtcGxlLmNvbS9zdWI",
      ),
    ).toEqual({
      kind: "url",
      url: "https://example.com/sub",
    });
  });

  it("decodes a base64 subscription link or sing-box document", () => {
    expect(subscriptionFromQr("aHR0cHM6Ly9leGFtcGxlLmNvbS9zdWI")).toEqual({
      kind: "url",
      url: "https://example.com/sub",
    });
    const doc = btoa('{"outbounds":[{"type":"direct","tag":"direct"}]}');
    expect(subscriptionFromQr(doc)).toEqual({
      kind: "file",
      content: '{"outbounds":[{"type":"direct","tag":"direct"}]}',
    });
  });

  it("accepts a raw sing-box document and rejects node share links", () => {
    expect(subscriptionFromQr('{"endpoints":[]}')).toEqual({
      kind: "file",
      content: '{"endpoints":[]}',
    });
    expect(subscriptionFromQr("vmess://abc")).toBeNull();
    expect(subscriptionFromQr("vmess://abc?url=https://example.com/sub")).toBeNull();
    expect(subscriptionFromQr("foo://install?url=https://example.com/sub")).toBeNull();
    expect(subscriptionFromQr("javascript:alert(1)")).toBeNull();
    expect(subscriptionFromQr("")).toBeNull();
  });
});
