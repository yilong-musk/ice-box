// SPDX-License-Identifier: GPL-3.0-or-later

import assert from "node:assert/strict";
import test from "node:test";
import { SUPPORTED_LANGUAGES } from "../../desktop/src/lib/language.ts";
import { DEMO_SCENES, demoDirectRule, demoLandingCountry } from "./demo-locale.ts";

test("every shipped language has its own demo scene", () => {
  for (const language of SUPPORTED_LANGUAGES) {
    const scene = DEMO_SCENES[language];
    assert.equal(scene.origin.length, 2, language);
    assert.equal(scene.fallback.length, 2, language);
    assert.match(scene.geo, /^[a-z]{2}$/, language);
    assert.match(scene.localHost, /^www\.example\./, language);
    assert.equal(demoDirectRule(language), `geoip=${scene.geo} => route(direct)`);
  }
});

test("each region is used by at most one demo language", () => {
  assert.equal(DEMO_SCENES.zh.origin, "CN");
  assert.equal(DEMO_SCENES.zh.localHost, "www.example.cn");
  assert.equal(DEMO_SCENES["zh-TW"].origin, "TW");
  for (const language of SUPPORTED_LANGUAGES) {
    if (language === "zh") continue;
    assert.notEqual(DEMO_SCENES[language].origin, "CN", language);
    assert.notEqual(DEMO_SCENES[language].localHost, "www.example.cn", language);
  }
});

test("a flag selects the country and a flagless name uses the scene fallback", () => {
  for (const language of SUPPORTED_LANGUAGES) {
    assert.equal(demoLandingCountry("🇺🇸 Los Angeles / edge-03", language), "US");
    assert.equal(
      demoLandingCountry("Hong Kong / edge-06", language),
      DEMO_SCENES[language].fallback,
    );
    assert.equal(demoLandingCountry("香港 01", language), DEMO_SCENES[language].fallback);
    assert.equal(demoLandingCountry("unnamed", language), DEMO_SCENES[language].fallback);
  }
  assert.equal(demoLandingCountry("unnamed", "de"), "NL");
  assert.equal(demoLandingCountry("unnamed", "zh"), "HK");
});
