import type { Page } from "@playwright/test"

import { ACTION_LOG_GLOBAL, type ActionEntry, type ActionLogView, type Summary } from "../src/lib/action-log"

/** The effects of `type` the page's chat ran so far, as its action log summarized them. */
export function loggedEffects(page: Page, type: string): Promise<Summary[]> {
  return page.evaluate(
    ({ global, type }) =>
      ((window as unknown as Record<string, ActionLogView | undefined>)[global]?.entries() ?? []).flatMap((entry) =>
        entry.effects.filter((effect) => effect.type === type)
      ),
    { global: ACTION_LOG_GLOBAL, type }
  )
}

/** What the page's chat logged after the entry numbered `seq`; every entry for 0. */
export function loggedSince(page: Page, seq: number): Promise<ActionEntry[]> {
  return page.evaluate(
    ({ global, seq }) => (window as unknown as Record<string, ActionLogView | undefined>)[global]?.since(seq) ?? [],
    { global: ACTION_LOG_GLOBAL, seq }
  )
}

/** The number of the last entry the page's chat logged, or 0. */
export async function lastLogged(page: Page): Promise<number> {
  return (await loggedSince(page, 0)).at(-1)?.seq ?? 0
}
