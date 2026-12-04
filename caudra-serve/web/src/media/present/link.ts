import { MAX_SLIDE_NUMBER, MAX_STEP } from "@/drawing/slide-limits"
import type { Place, Position } from "./navigation"

const ROLES = ["presenter", "audience"] as const

/** Which window of a talk Present is: the presenter's, with notes and a timer, or the audience's,
 * which follows it. */
export type PresentRole = (typeof ROLES)[number]

/** The address fields that present a deck the address's `file` names: `slide` counts from 1 as
 * Present numbers slides, `step` from 0, and `role` names the window of a talk, none for Present
 * alone. */
export interface PresentSearch {
  present?: 1
  slide?: number
  step?: number
  role?: PresentRole
}

export const NOT_PRESENTING: Record<keyof PresentSearch, undefined> = { present: undefined, slide: undefined, step: undefined, role: undefined }

/** The Present fields of a parsed address, without those it holds no valid value for. */
export function presentSearchOf(search: Record<string, unknown>): PresentSearch {
  if (search.present !== 1 && search.present !== true) return {}
  const slide = wholeIn(search.slide, 1, MAX_SLIDE_NUMBER)
  const step = wholeIn(search.step, 0, MAX_STEP)
  const role = ROLES.find((known) => known === search.role)
  return { present: 1, ...(slide !== null && { slide }), ...(step !== null && { step }), ...(role && { role }) }
}

/** Where an address that presents a deck puts Present, or null for one that does not. */
export function linkedPlace(search: PresentSearch): Place | null {
  return search.present === 1 ? { id: null, slide: (search.slide ?? 1) - 1, step: search.step ?? 0 } : null
}

/** The address fields that present a deck at `at`. */
export function presentSearch(at: Position): Required<Omit<PresentSearch, "role">> {
  return { present: 1, slide: at.slide + 1, step: at.step }
}

/** `value` when it is a whole number from `lowest` to `highest`, else null. */
export function wholeIn(value: unknown, lowest: number, highest: number): number | null {
  return typeof value === "number" && Number.isInteger(value) && value >= lowest && value <= highest ? value : null
}
