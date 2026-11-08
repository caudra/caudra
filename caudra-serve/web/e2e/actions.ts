import type { Page } from "@playwright/test"

import { ACTION_LOG_GLOBAL, type ActionLogView, type Summary } from "../src/lib/action-log"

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
