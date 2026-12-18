import { z } from "zod"

import type { Board, BoardApi, BoardCard } from "@/board/api"
import { launchDraft } from "@/board/launch"
import type { WorktreeRef } from "@/center/model"
import { issueConnections, sameHost } from "@/integrations/connection"
import type { Integrations, Issue, IssueDetail } from "@/integrations/schema"
import { nodeIdSchema } from "@/lib/node"

/** How many cards and issues a project queue lists. */
export const QUEUE_LIMIT = 20
/** How many pages of issues a project queue reads to fill itself. */
const MAX_ISSUE_PAGES = 4
export const CARD_GONE = "This card is no longer on the board."
export const HANDOFF_CHANGED = "This changed since you opened it. Check the new text, then start again."
export const HANDOFF_BUSY = "This session is already starting."
export const HANDOFF_DONE = "A session already started from this. Find it in the session list."

/** A checkout on a machine, as a link names it. */
export const handoffPlaceSchema = z.object({ node: nodeIdSchema, worktree: z.string().min(1) })

/** What a session is handed: a board card, or a code host issue, and the checkout it is offered to start in. */
export const handoffSourceSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("card"), place: handoffPlaceSchema, card: z.string().min(1) }),
  z.object({ kind: z.literal("issue"), place: handoffPlaceSchema, connection: z.string().min(1), key: z.string().min(1), repo: z.string().min(1).optional() }),
])

export type HandoffSource = z.infer<typeof handoffSourceSchema>

/** What a handed session is first asked, as read at one revision of its source, which `stamp` names. */
export interface Handoff {
  title: string
  text: string
  stamp: string
}

export interface HandoffReaders {
  board: (place: WorktreeRef) => Pick<BoardApi, "board">
  issue: (connection: string, key: string, repo?: string) => Promise<IssueDetail>
}

/** How a start went: `busy` while another start of the source is on its way, `done` once one
 * started a session, and `interrupted` when the screen closed or its connection dropped while
 * the text was read again. */
export type HandoffOutcome =
  | { kind: "started"; session: string }
  | { kind: "changed"; current: Handoff }
  | { kind: "busy" }
  | { kind: "done" }
  | { kind: "interrupted" }

export interface HandoffRun {
  read: () => Promise<Handoff>
  /** Whether the start may still go ahead once the text is read again. */
  proceed: () => boolean
  prepare?: () => Promise<void>
  start: (text: string) => Promise<string>
  started: (session: string) => void
}

type IssuePage = { items: Issue[]; next_cursor: string | null }
type ListIssues = (connection: string, query: { query: string; repo?: string; cursor?: string }) => Promise<IssuePage>

/** The cards of `board` still to do: neither archived nor in a done lane, in lane order, at most `limit`. */
export function queueCards(board: Board, limit = QUEUE_LIMIT): BoardCard[] {
  const open = board.lanes.filter(lane => !lane.done).map(lane => lane.id)
  return board.cards
    .filter(card => card.archivedAt === null && open.includes(card.lane))
    .sort((a, b) => open.indexOf(a.lane) - open.indexOf(b.lane))
    .slice(0, limit)
}

/** What a session started from `issue` is first asked: its key and title, its link, then its body. */
export function issueDraft(issue: Pick<IssueDetail, "key" | "title" | "url" | "body">): string {
  return [`${issue.key}: ${issue.title.trim()}`, issue.url, issue.body.trim()].filter(Boolean).join("\n\n")
}

/** `source` as it is now. A card is stamped with its revision and lane. An issue is stamped with
 * its text, since a comment or a label moves its update time without changing what it asks.
 * Rejects when the card is gone. */
export async function readHandoff(source: HandoffSource, readers: HandoffReaders): Promise<Handoff> {
  if (source.kind === "issue") {
    const issue = await readers.issue(source.connection, source.key, source.repo)
    const text = issueDraft(issue)
    return { title: `${issue.key}: ${issue.title}`, text, stamp: text }
  }
  const board = await readers.board(source.place).board()
  const card = board.cards.find(item => item.id === source.card && item.archivedAt === null)
  if (card === undefined) throw new Error(CARD_GONE)
  return { title: card.title, text: launchDraft([card], board.lanes), stamp: `${card.revision}:${card.lane}` }
}

function handoffKey(source: HandoffSource): string {
  const { node, worktree } = source.place
  return JSON.stringify([node, worktree, source.kind === "card" ? source.card : [source.connection, source.repo ?? "", source.key]])
}

/** Starts sessions from sources, each once: a start runs only while the
 * source still reads as `shown`, the text the user saw, and no other start of
 * it is on its way or has started a session. */
export function createHandoffs() {
  const starting = new Set<string>()
  const started = new Set<string>()
  return async function startHandoff(source: HandoffSource, shown: Handoff, run: HandoffRun): Promise<HandoffOutcome> {
    const key = handoffKey(source)
    if (started.has(key)) return { kind: "done" }
    if (starting.has(key)) return { kind: "busy" }
    starting.add(key)
    try {
      const check = (current: Handoff): HandoffOutcome | null => {
        if (current.stamp !== shown.stamp || current.text !== shown.text) return { kind: "changed", current }
        return run.proceed() ? null : { kind: "interrupted" }
      }
      const stopped = check(await run.read())
      if (stopped) return stopped
      if (run.prepare) {
        await run.prepare()
        if (!run.proceed()) return { kind: "interrupted" }
        const changed = check(await run.read())
        if (changed) return changed
      }
      const session = await run.start(shown.text)
      started.add(key)
      run.started(session)
      return { kind: "started", session }
    } finally {
      starting.delete(key)
    }
  }
}

export type StartHandoff = ReturnType<typeof createHandoffs>

/** Where a project's issues come from: the connection on the host of the repository at `remote`
 * whose service keeps issues per repository, and that repository. Null when there is none. */
export function issueSource(catalog: Integrations, remote: { host: string; path: string } | null | undefined): { connection: string; repo: string } | null {
  if (!remote) return null
  const forge = issueConnections(catalog).find(connection =>
    sameHost(connection.host, remote.host) && catalog.integrations.some(descriptor => descriptor.id === connection.integration && descriptor.capabilities.repositories))
  return forge === undefined ? null : { connection: forge.id, repo: remote.path }
}

/** The open issues of `source` assigned to the connected account, page after page until `limit`. */
export async function assignedIssues(list: ListIssues, { connection, repo }: { connection: string; repo: string }, limit = QUEUE_LIMIT): Promise<Issue[]> {
  const items: Issue[] = []
  let cursor: string | undefined
  for (let page = 0; page < MAX_ISSUE_PAGES && items.length < limit; page += 1) {
    const found = await list(connection, { query: "", repo, ...(cursor === undefined ? {} : { cursor }) })
    items.push(...found.items.filter(issue => !issue.done && !items.some(known => known.key === issue.key)))
    if (found.next_cursor === null) break
    cursor = found.next_cursor
  }
  return items.slice(0, limit)
}
