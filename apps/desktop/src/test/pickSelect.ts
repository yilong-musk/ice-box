// SPDX-License-Identifier: GPL-3.0-or-later

import { fireEvent, waitFor, within } from "@testing-library/react";

/** jsdom has no PointerEvent, so tests open the list the way the keyboard does. */
export async function openSelectList(trigger: HTMLElement): Promise<HTMLElement> {
  fireEvent.keyDown(trigger, { key: "ArrowDown" });
  await waitFor(() => {
    if (trigger.getAttribute("aria-expanded") !== "true") {
      throw new Error("GlassSelect stayed closed");
    }
  });
  const list = document.getElementById(trigger.getAttribute("aria-controls") ?? "");
  if (!list) {
    throw new Error("GlassSelect list did not open");
  }
  return list;
}

/** Open one GlassSelect and choose the option with this accessible name. */
export async function pickSelectOption(trigger: HTMLElement, name: string) {
  const list = await openSelectList(trigger);
  fireEvent.click(within(list).getByRole("option", { name }));
}
