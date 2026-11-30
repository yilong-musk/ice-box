// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useLayoutEffect, useState } from "react";

type Shown<T> = {
  value: T;
  /** `performance.now()` time the value goes away. */
  deadline: number;
};

/**
 * A value that reverts to `idle` a while after it is shown, such as a toast or
 * a "Copied" flash. `show(value, ms)` replaces any value still up.
 *
 * Pages stay mounted inside a hidden `<Activity>`, which tears down effects but
 * keeps state, so a timer owned by an effect is lost on a tab switch and the
 * value would stay up. The value instead carries a `performance.now()`
 * deadline, and a reveal after it drops the value before it paints.
 */
export function useTransient<T>(idle: T): [T, (value: T, ms: number) => void, () => void] {
  const [shown, setShown] = useState<Shown<T> | null>(null);

  const show = useCallback((value: T, ms: number) => {
    setShown({ value, deadline: performance.now() + ms });
  }, []);

  const clear = useCallback(() => {
    setShown(null);
  }, []);

  // A layout effect, so a value whose time ran out while hidden is dropped
  // before the revealed page paints.
  useLayoutEffect(() => {
    if (!shown) return;
    const expire = () => setShown((current) => (current === shown ? null : current));
    const left = shown.deadline - performance.now();
    if (left <= 0) {
      expire();
      return;
    }
    const id = window.setTimeout(expire, left);
    return () => window.clearTimeout(id);
  }, [shown]);

  return [shown ? shown.value : idle, show, clear];
}
