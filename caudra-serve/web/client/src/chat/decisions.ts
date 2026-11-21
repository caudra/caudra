import type { StructuredEvent } from "@/acp/structured"
import type { Decision, ToolItem } from "@/chat/types"

export type DecisionEvent = Extract<StructuredEvent, { type: "decision" | "decision_pending" | "decision_settled" }>
const MAX_CHIPS = 2
const TONES = ["quiet", "shadow", "pending", "acted", "loud"] as const
type Tone = typeof TONES[number]

export function recordDecision(held: readonly Decision[], event: DecisionEvent, now: number | null): readonly Decision[] {
  const subject = "tool" in event.anchor ? event.anchor.tool : "turn"
  const { feature } = event
  const same = (d: Decision) => d.subject === subject && d.feature === feature
  const slot = held.find(d => d.state === "pending" && same(d))
  const base = { subject, feature, label: event.label ?? feature, chip: event.chip ?? feature }
  const since = slot?.state === "pending" ? slot.since : now
  const elapsed = slot && now !== null && since !== null ? { took: Math.max(0, now - since) } : {}
  let next: Decision
  switch (event.type) {
    case "decision": {
      const { mode, outcome, summary, details, screening, tone } = event
      next = { ...base, state: "settled", mode, outcome, summary, details, screening, tone: tone ?? "acted", ...elapsed }
      break
    }
    case "decision_pending":
      next = { ...base, state: "pending", since, phase: event.phase }
      break
    case "decision_settled":
      if (event.chip === undefined) return slot ? held.filter(d => d !== slot) : held
      if (!slot && held.some(same)) return held
      next = { ...base, state: "quiet", cause: event.cause, details: event.details ?? [], ...elapsed }
      break
  }
  if (!slot) return [...held, next]
  return held.map(d => d === slot ? next : d)
}

export function settleCallDecisions(held: readonly Decision[]): readonly Decision[] {
  return held.filter(d => d.state !== "pending" || d.subject === "turn")
}

export function headerDecisions(item: ToolItem) {
  return item.decisions?.filter(d => d.subject === "turn" || d.subject === item.id)
}

export type DecisionTone = Tone
export interface DecisionChip { words: string; tone: DecisionTone; since?: number | null; took?: number }

export const DECISIONS_TITLE = "Decisions"
export const DECISION_DETAILS = "Decision details"
export const SHADOW_TAG = "shadow"
const WORD_SEPARATOR = " · "

function plural(count: number, noun: string): string {
  return `${count} ${noun}${count === 1 ? "" : "s"}`
}

/** How a decision's detail is coloured: a settled one by its own tone, any other by its state. */
export function decisionTone(decision: Decision): DecisionTone {
  return decision.state === "settled" ? decision.tone : decision.state
}

/** What a decision's detail says first: its summary once settled, its cause where it went quiet, its chip while it runs. */
export function decisionHeadline(decision: Decision): string {
  if (decision.state === "settled") return decision.summary
  return decision.state === "quiet" ? [decision.cause, decision.chip].filter(Boolean).join(WORD_SEPARATOR) : `${decision.chip}…`
}

export function screeningTag(screening: string): string {
  return `screening ${screening.replaceAll("_", " ")}`
}

/** What the chips of `decisions` read as to a screen reader. */
export function decisionsLabel(decisions: readonly Decision[]): string {
  return `${plural(decisions.length, "decision")}: ${decisions.map(d => d.chip).join(", ")}`
}

/** The one chip a folded run of calls shows for the loud decisions inside it. */
export function warningChips(count: number): DecisionChip[] {
  return [{ words: plural(count, "warning"), tone: "loud" }]
}

/** The settled loud decisions of `tools`, which a folded run of them still warns of. */
export function loudDecisions(tools: readonly Pick<ToolItem, "decisions">[]): Decision[] {
  return tools.flatMap(tool => tool.decisions?.filter(d => d.state === "settled" && d.tone === "loud") ?? [])
}

export function decisionChips(decisions: readonly Decision[], counted: boolean): DecisionChip[] {
  const noted = decisions.filter(d => d.state !== "quiet")
  if (!noted.length) {
    const longest = decisions.reduce<number | undefined>((ms, d) => d.state === "quiet" && d.took !== undefined ? Math.max(ms ?? 0, d.took) : ms, undefined)
    return decisions.length ? [{ words: "checked", tone: "quiet", took: longest }] : []
  }
  const chips: DecisionChip[] = noted.map(d => d.state === "pending" ? { words: `${d.chip}…`, tone: "pending", since: d.since } : { words: d.chip, tone: d.tone, took: d.took })
  if (!counted && chips.length <= MAX_CHIPS) return chips
  const loudest = chips.reduce((a, b) => TONES.indexOf(b.tone) > TONES.indexOf(a.tone) ? b : a)
  const since = chips.reduce<number | undefined>((at, c) => c.since == null ? at : Math.min(at ?? c.since, c.since), undefined)
  return [{ words: plural(chips.length, "decision"), tone: loudest.tone, since }]
}
