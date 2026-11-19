import type { BoardCard, BoardLane } from "@/board/api"

/** Lane names, as {@link laneKey} writes them, that say work is under way. */
const WORKING_LANES = ["inprogress", "doing", "wip"]
/** Lane names, as {@link laneKey} writes them, that say work waits for review. */
const REVIEW_LANES = ["review", "inreview", "codereview"]

/** What a session started from `card` is first asked: its title, then its description. */
export function cardDraft(card: Pick<BoardCard, "title" | "description">): string {
  return [card.title.trim(), card.description.trim()].filter(Boolean).join("\n\n")
}

/** `name` in lower case without spaces, dashes and underscores. */
function laneKey(name: string): string {
  return name.toLowerCase().replace(/[\s_-]+/g, "")
}

/** The lanes a session started from a card moves it to: the one that says
 * work is under way, and the one that says it waits for review, else the lane
 * right before the first done lane when that comes after the first. Neither
 * is ever a done lane. */
export function workLanes(lanes: BoardLane[]): { working?: BoardLane; review?: BoardLane } {
  const named = (names: string[]) => lanes.find(lane => !lane.done && names.includes(laneKey(lane.name)))
  const working = named(WORKING_LANES)
  const beforeDone = lanes[lanes.findIndex(lane => lane.done) - 1]
  const fallback = working !== undefined && beforeDone !== undefined && lanes.indexOf(beforeDone) > lanes.indexOf(working) ? beforeDone : undefined
  return { working, review: named(REVIEW_LANES) ?? fallback }
}

/** `items` joined as a sentence lists them: `a`, `a and b`, `a, b and c`. */
function listed(items: string[]): string {
  return items.length < 2 ? items.join("") : `${items.slice(0, -1).join(", ")} and ${items.at(-1)}`
}

/** Tells a session's agent to keep the cards `cards` current on the board
 * with the `board` module: into the working lane as it starts, into the
 * review lane as it finishes, never into a done lane. */
export function boardInstruction(cards: string[], lanes: BoardLane[]): string {
  const { working, review } = workLanes(lanes)
  const them = cards.length === 1 ? "it" : "them"
  const steps = [working && `to "${working.name}" when you start`, review && `to "${review.name}" when you finish`].filter(Boolean)
  const moves = steps.length === 0 ? "" : `: move ${them} ${steps.join(" and ")}`
  const ids = listed(cards.map(card => `\`${card}\``))
  return `Keep board ${cards.length === 1 ? "card" : "cards"} ${ids} current with the \`board\` module of the \`code\` tool${moves}. Never move ${them} to a done lane.`
}

/** What a session started from `cards` is first asked: each card's title and
 * description, then how to keep the cards current. */
export function launchDraft(cards: [BoardCard, ...BoardCard[]], lanes: BoardLane[]): string {
  return [...cards.map(cardDraft), boardInstruction(cards.map(card => card.id), lanes)].filter(Boolean).join("\n\n")
}
