import { z } from "zod"

import { WorkbenchError, type workbenchClient } from "@/workbench/client"

const STALE_STATUS = 409

const refKindSchema = z.enum(["commit", "branch", "change_request"])
const laneSchema = z.object({ id: z.string(), name: z.string(), done: z.boolean() })
const cardSchema = z.object({
  id: z.string(),
  lane: z.string(),
  title: z.string(),
  description: z.string(),
  labels: z.array(z.string()),
  revision: z.number(),
  createdAt: z.number(),
  updatedAt: z.number(),
  archivedAt: z.number().nullable(),
  sessions: z.array(z.object({ session: z.string(), how: z.enum(["launched", "manual", "agent"]), linkedAt: z.number(), title: z.string(), cwd: z.string() })),
  refs: z.array(z.object({ kind: refKindSchema, value: z.string() })),
})
const boardSchema = z.object({ repository: z.string(), clock: z.number(), lanes: z.array(laneSchema), cards: z.array(cardSchema) })
const staleSchema = z.object({ reason: z.literal("stale"), current: cardSchema })
const commitsSchema = z.object({ commits: z.array(z.object({ commit: z.string(), session: z.string(), title: z.string(), cwd: z.string() })) })
const cardsSchema = z.object({ repository: z.string(), clock: z.number(), cards: z.array(z.object({ id: z.string(), title: z.string(), pinned: z.boolean().optional() })) })

export type BoardLane = z.infer<typeof laneSchema>
export type BoardCard = z.infer<typeof cardSchema>
export type CardSession = BoardCard["sessions"][number]
export type CardRef = BoardCard["refs"][number]
export type RefKind = z.infer<typeof refKindSchema>
/** A commit a session linked to a card made, and that session. */
export type CardCommit = z.infer<typeof commitsSchema>["commits"][number]
/** Cards a session or a commit names, with the clock of the board they were read from. */
export type NamedCards = z.infer<typeof cardsSchema>
/** A repository's lanes in order, and its cards by lane, then position. */
export type Board = z.infer<typeof boardSchema>
/** Where a lane or card goes among its siblings: at the end when neither is named. */
export type Place = { before?: string; after?: string }
export type NewCard = { title: string; description?: string; labels?: string[]; lane?: string }
/** The fields an edit replaces. `lane` moves the card to the end of that lane in the same change. */
export type CardEdit = { title?: string; description?: string; labels?: string[]; archived?: boolean; lane?: string }
/** One change to several cards. `move` puts the cards at the end of `lane` in the order given. */
export type BulkAction = { action: "move"; lane: string } | { action: "addLabel" | "removeLabel"; label: string } | { action: "archive" | "unarchive" | "delete" }
export type BoardApi = ReturnType<typeof boardApi>

/** The board of the worktree `client` serves. Every change answers the whole board. */
export function boardApi(client: Pick<ReturnType<typeof workbenchClient>, "send" | "url">) {
  const change = async (suffix: string, body: object) => {
    const response = await client.send(client.url(`board/${suffix}`), { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })
    return boardSchema.parse(await response.json())
  }
  const read = async (suffix: string, query: Record<string, string>) =>
    (await client.send(client.url(`board/${suffix}`, query))).json() as Promise<unknown>
  return {
    board: async () => boardSchema.parse(await (await client.send(client.url("board"))).json()),
    createLane: (name: string, place: Place = {}) => change("lane/create", { name, ...place }),
    updateLane: (lane: string, edit: { name?: string; done?: boolean }) => change("lane/update", { lane, ...edit }),
    moveLane: (lane: string, place: Place) => change("lane/move", { lane, ...place }),
    deleteLane: (lane: string, moveTo?: string) => change("lane/delete", { lane, moveTo }),
    createCard: (card: NewCard) => change("card/create", card),
    updateCard: (card: string, revision: number, edit: CardEdit) => change("card/update", { card, revision, ...edit }),
    moveCard: (card: string, lane: string, place: Place) => change("card/move", { card, lane, ...place }),
    deleteCard: (card: string) => change("card/delete", { card }),
    /** Makes `action` to every card in `cards`, or to none of them. */
    bulk: (cards: string[], action: BulkAction) => change("card/bulk", { cards, ...action }),
    /** Links a session the node shows; `launched` says the card started it. */
    linkSession: (card: string, session: string, launched = false) => change("card/link", { card, session, launched }),
    unlinkSession: (card: string, session: string) => change("card/unlink", { card, session }),
    addRef: (card: string, ref: CardRef) => change("card/ref/add", { card, ...ref }),
    removeRef: (card: string, ref: CardRef) => change("card/ref/remove", { card, ...ref }),
    /** The commits the card's linked sessions made, newest first. */
    cardCommits: async (card: string) => commitsSchema.parse(await read("card/commits", { card })).commits,
    /** The cards linked to `session`, read without making the board. */
    sessionCards: async (session: string) => cardsSchema.parse(await read("session", { session })),
    /** The cards that pin `commit` or are linked to the session that made it. */
    commitCards: async (commit: string) => cardsSchema.parse(await read("commit", { commit })),
  }
}

/** The card as it is now, when `error` refused an edit made against an older revision. */
export function staleCard(error: unknown): BoardCard | null {
  if (!(error instanceof WorkbenchError) || error.status !== STALE_STATUS) return null
  const stale = staleSchema.safeParse(error.body)
  return stale.success ? stale.data.current : null
}
