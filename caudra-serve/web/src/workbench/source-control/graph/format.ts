import type { GitGraph } from "../../schema"

export type Ref = GitGraph["commits"][number]["refs"][number]

const UNITS: [Intl.RelativeTimeFormatUnit, number][] = [
  ["year", 365 * 24 * 3600],
  ["month", 30 * 24 * 3600],
  ["week", 7 * 24 * 3600],
  ["day", 24 * 3600],
  ["hour", 3600],
  ["minute", 60],
]
const relative = new Intl.RelativeTimeFormat("en", { numeric: "auto" })

/** How long before `now` the Unix time `seconds` was, such as "3 days ago". */
export function relativeTime(seconds: number, now = Date.now()): string {
  const elapsed = Math.round(now / 1000) - seconds
  const [unit, size] = UNITS.find(([, size]) => Math.abs(elapsed) >= size) ?? ["second", 1]
  return relative.format(-Math.trunc(elapsed / size), unit)
}

/** The ref a row's badge names, and the rest, which a "+N" badge counts. A
 * detached `HEAD` gets no badge of its own. */
export function badgeRefs(refs: readonly Ref[]): { shown: Ref | null; hidden: Ref[] } {
  const named = refs.filter(ref => ref.kind !== "head" || ref.name !== "HEAD")
  return { shown: named[0] ?? null, hidden: named.slice(1) }
}
