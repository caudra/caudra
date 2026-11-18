import type { ChangeRequest, RequestRef } from "@/integrations/schema"

export type Sweep = readonly string[] | null
export type SweepEvent = { type: "start" | "enter"; key: string; eligible: boolean } | { type: "cancel" | "release" }
export function sweepModel(state: Sweep, event: SweepEvent): Sweep {
  if (!("key" in event)) return null
  if (!event.eligible) return state
  if (event.type === "start") return [event.key]
  return state === null || state.includes(event.key) ? state : [...state, event.key]
}
export function requestKey({ host, repo, number }: RequestRef): string { return JSON.stringify([host, repo, number]) }
export function quickActions(request: Pick<ChangeRequest, "state" | "draft">): ("close" | "merge" | "ready" | "reopen")[] {
  if (request.state === "merged") return []
  if (request.state === "closed") return ["reopen"]
  return ["close", request.draft ? "ready" : "merge"]
}
export function closeSummary(total: number, closed: number, noun: string, sigil: string, errors: { number: number; reason: string }[]) {
  const count = closed === total ? String(closed) : `${closed} of ${total}`
  return { title: `Closed ${count} ${noun}${total === 1 ? "" : "s"}`, description: errors.slice(0, 3).map(error => `${sigil}${error.number}: ${error.reason}`).join("\n") }
}
