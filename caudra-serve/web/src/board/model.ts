import type { SessionStatus } from "@/events/stream"
import { checkoutAt, worktreeName, type Project, type Worktree } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import type { Board, BoardCard, BoardLane, CardSession, Place } from "@/board/api"

/** Chip colours from the theme's chart palette, so labels read in light and dark themes. */
export const LABEL_TONES = [
  "border-chart-1/50 bg-chart-1/15",
  "border-chart-2/50 bg-chart-2/15",
  "border-chart-3/50 bg-chart-3/15",
  "border-chart-4/50 bg-chart-4/15",
  "border-chart-5/50 bg-chart-5/15",
] as const
const FNV_OFFSET = 0x811c9dc5
const FNV_PRIME = 0x01000193
/** A change request's page on a forge: GitHub's `pull`, Gitea's and Forgejo's `pulls`, GitLab's `-/merge_requests`. */
const CHANGE_REQUEST_URL = /^\/(.+?)\/(?:-\/merge_requests|pulls?)\/(\d+)\/?$/
/** `owner/repo#12`, or `#12` in the worktree's own repository. */
const CHANGE_REQUEST_SHORT = /^(?:([^\s#]+\/[^\s#]+))?#(\d+)$/
/** How a session came to be linked to a card. */
export const LINK_HOW: Record<CardSession["how"], string> = { launched: "Started from this card", manual: "Linked", agent: "Linked by its agent" }
/** How many reads in a row may fail before the page waits for the next
 * clock the stream tells, or for the stream to come back. */
export const BOARD_READ_TRIES = 3
/** How many sessions the link picker lists, newest first. */
export const LINKABLE_SESSIONS = 200
/** Lane names, as {@link laneKey} writes them, that say work is under way. */
const WORKING_LANES = ["inprogress", "doing", "wip"]
/** Lane names, as {@link laneKey} writes them, that say work waits for review. */
const REVIEW_LANES = ["review", "inreview", "codereview"]

/** Which cards a board shows. `session` keeps the cards linked to that
 * session, and `working` those linked to a session at work now. */
export interface BoardFilter {
  query: string
  labels: string[]
  archived: boolean
  session: string | null
  working: boolean
}

export const NO_FILTER: BoardFilter = { query: "", labels: [], archived: false, session: null, working: false }

/** Whether to read a board again: the stream told of a clock past the one
 * read, no read is on its way, and fewer than {@link BOARD_READ_TRIES} reads
 * failed since. */
export function readAgain(told: number | undefined, read: number | undefined, reading: boolean, failures: number): boolean {
  return told !== undefined && read !== undefined && told > read && !reading && failures < BOARD_READ_TRIES
}

/** A repository a board can switch to: its project, and the main checkout whose board tab opens. */
export interface BoardRepository {
  project: Project
  main: Worktree
}

/** The repositories among `projects` listed by `tree`'s instance, and the one `tree` checks out. */
export function boardRepositories(projects: Project[], tree: Pick<Worktree, "id" | "instance">): { repositories: BoardRepository[]; current?: BoardRepository } {
  const repositories = projects.flatMap(project => {
    const main = project.instance === tree.instance ? project.worktrees?.find(worktree => worktree.main) : undefined
    return main === undefined ? [] : [{ project, main }]
  })
  return { repositories, current: repositories.find(({ project }) => project.worktrees?.some(worktree => worktree.id === tree.id)) }
}

/** The tone of `label`, the same for the same text wherever it shows. */
export function labelTone(label: string): (typeof LABEL_TONES)[number] {
  let hash = FNV_OFFSET
  for (const char of label.toLowerCase()) hash = Math.imul(hash ^ char.codePointAt(0)!, FNV_PRIME) >>> 0
  return LABEL_TONES[hash % LABEL_TONES.length]!
}

/** Whether `filter` shows `card`: every word of its query in the title or
 * description, any of its labels, and archived cards only when asked. */
export function shows(filter: BoardFilter, card: BoardCard, working: (session: string) => boolean = () => false): boolean {
  if (card.archivedAt !== null && !filter.archived) return false
  if (filter.labels.length > 0 && !filter.labels.some(label => card.labels.includes(label))) return false
  if (filter.session !== null && !card.sessions.some(link => link.session === filter.session)) return false
  if (filter.working && !card.sessions.some(link => working(link.session))) return false
  const text = `${card.title}\n${card.description}`.toLowerCase()
  return filter.query.toLowerCase().split(/\s+/).every(word => text.includes(word))
}

/** Whether `filter` hides any card. */
export function filtering(filter: BoardFilter): boolean {
  return filter.query.trim() !== "" || filter.labels.length > 0 || filter.archived !== NO_FILTER.archived || filter.session !== null || filter.working
}

/** What an open session does: works, waits on the reader, or rests. */
export type Activity = "working" | "waiting" | "open"

/** What the session `status` tells of does, or null where it is open nowhere. */
export function activityOf(status: SessionStatus | undefined): Activity | null {
  if (status === undefined || status.holder === null) return null
  if (status.state === "working") return "working"
  return typeof status.state === "object" && status.state !== null ? "waiting" : "open"
}

/** Every session linked to a card on the board, once each, in the order first linked. */
export function boardSessions(cards: BoardCard[]): CardSession[] {
  const seen = new Map<string, CardSession>()
  for (const link of cards.flatMap(card => card.sessions).sort((a, b) => a.linkedAt - b.linkedAt)) if (!seen.has(link.session)) seen.set(link.session, link)
  return [...seen.values()]
}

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

/** The labels on `cards`, archived ones too, that `taken` lacks and that hold
 * `query` in any case, the most used first, then by name. */
export function labelSuggestions(cards: Pick<BoardCard, "labels">[], taken: string[], query: string): string[] {
  const uses = new Map<string, number>()
  for (const label of cards.flatMap(card => card.labels)) uses.set(label, (uses.get(label) ?? 0) + 1)
  const wanted = query.trim().toLowerCase()
  return [...uses]
    .filter(([label]) => !taken.includes(label) && label.toLowerCase().includes(wanted))
    .sort(([a, used], [b, other]) => other - used || a.localeCompare(b))
    .map(([label]) => label)
}

/** A session to link, and the name of the checkout it works in. */
export type CheckoutSession = { session: ListedSession; checkout: string }

/** The sessions each checkout of a repository lists, once each, the newest
 * first, at most `limit`. */
export function checkoutSessions(checkouts: { checkout: string; sessions: ListedSession[] }[], limit = LINKABLE_SESSIONS): CheckoutSession[] {
  const seen = new Map<string, CheckoutSession>()
  for (const { checkout, sessions } of checkouts) for (const session of sessions) if (!seen.has(session.id)) seen.set(session.id, { session, checkout })
  const at = ({ session }: CheckoutSession) => Date.parse(session.updatedAt ?? "") || 0
  return [...seen.values()].sort((a, b) => at(b) - at(a)).slice(0, limit)
}

/** The checkout among `projects` that holds `cwd`, named by its branch or directory, or null outside one. */
export function checkoutNameAt(cwd: string, projects: Project[]): string | null {
  const worktree = checkoutAt(cwd, projects)?.worktree
  return worktree === undefined ? null : worktreeName(worktree)
}

/** The change request `value` names, as a change-request tab opens it: a
 * forge URL, or `owner/repo#12` and `#12` on `remote`, the worktree's own
 * host and repository. Null when it names none. */
export function changeRequestRef(value: string, remote?: { host: string; path: string } | null): { host: string; repo: string; number: number } | null {
  const text = value.trim()
  const short = CHANGE_REQUEST_SHORT.exec(text)
  if (short) {
    const repo = short[1] ?? remote?.path
    return remote && repo ? { host: remote.host.toLowerCase(), repo, number: Number(short[2]) } : null
  }
  let url: URL
  try { url = new URL(text) } catch { return null }
  const page = CHANGE_REQUEST_URL.exec(url.pathname)
  if (!/^https?:$/.test(url.protocol) || !page) return null
  return { host: url.host.toLowerCase(), repo: page[1]!, number: Number(page[2]) }
}

/** Every label on the board, sorted. */
export function boardLabels(cards: BoardCard[]): string[] {
  return [...new Set(cards.flatMap(card => card.labels))].sort((a, b) => a.localeCompare(b))
}

/** Where `moving` goes when dropped at `index` among `ids`, counted as they
 * show with `moving` still among them, or null when it would not move. */
export function dropPlace(ids: string[], moving: string, index: number): Place | null {
  const from = ids.indexOf(moving)
  if (from >= 0 && (index === from || index === from + 1)) return null
  const rest = ids.filter(id => id !== moving)
  const at = from >= 0 && from < index ? index - 1 : index
  if (rest.length === 0) return {}
  return at >= rest.length ? { after: rest.at(-1)! } : { before: rest[at]! }
}

/** Where `id` goes one step toward `step` among `ids`, or null at the edge. */
export function stepPlace(ids: string[], id: string, step: -1 | 1): Place | null {
  const target = ids[ids.indexOf(id) + step]
  if (target === undefined || !ids.includes(id)) return null
  return step < 0 ? { before: target } : { after: target }
}

/** `items` with `moved` where `place` says, or at `end` when it names no sibling there. */
function placed<T extends { id: string }>(items: T[], moved: T, place: Place, end: number): T[] {
  const rest = items.filter(item => item.id !== moved.id)
  const anchor = place.before ?? place.after
  const found = anchor === undefined ? -1 : rest.findIndex(item => item.id === anchor)
  const at = found < 0 ? Math.min(end, rest.length) : place.before !== undefined ? found : found + 1
  return [...rest.slice(0, at), moved, ...rest.slice(at)]
}

/** The board once `card` moved to `place` in `lane`, to show until the server answers. */
export function movedCard(board: Board, card: string, lane: string, place: Place): Board {
  const moving = board.cards.find(item => item.id === card)
  if (moving === undefined) return board
  const rest = board.cards.filter(item => item.id !== card)
  const last = rest.findLastIndex(item => item.lane === lane)
  return { ...board, cards: placed(board.cards, { ...moving, lane }, place, last < 0 ? rest.length : last + 1) }
}

/** The board once `lane` moved to `place`, to show until the server answers. */
export function movedLane(board: Board, lane: string, place: Place): Board {
  const moving = board.lanes.find(item => item.id === lane)
  return moving === undefined ? board : { ...board, lanes: placed(board.lanes, moving, place, board.lanes.length) }
}

/** `labels` with `label` added once, trimmed, or as they are when it is blank or there already. */
export function withLabel(labels: string[], label: string): string[] {
  const trimmed = label.trim()
  return trimmed === "" || labels.includes(trimmed) ? labels : [...labels, trimmed]
}
