import { z } from "zod"

import { WorkbenchError, type workbenchClient } from "@/workbench/client"

const STALE_STATUS = 409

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
  sessions: z.array(z.object({ session: z.string(), how: z.enum(["launched", "manual", "agent"]), linkedAt: z.number() })),
  refs: z.array(z.object({ kind: z.enum(["commit", "branch", "change_request"]), value: z.string() })),
})
const boardSchema = z.object({ repository: z.string(), clock: z.number(), lanes: z.array(laneSchema), cards: z.array(cardSchema) })
const staleSchema = z.object({ reason: z.literal("stale"), current: cardSchema })

export type BoardLane = z.infer<typeof laneSchema>
export type BoardCard = z.infer<typeof cardSchema>
/** A repository's lanes in order, and its cards by lane, then position. */
export type Board = z.infer<typeof boardSchema>
/** Where a lane or card goes among its siblings: at the end when neither is named. */
export type Place = { before?: string; after?: string }
export type NewCard = { title: string; description?: string; labels?: string[]; lane?: string }
export type CardEdit = { title?: string; description?: string; labels?: string[]; archived?: boolean }
export type BoardApi = ReturnType<typeof boardApi>

/** The board of the worktree `client` serves. Every change answers the whole board. */
export function boardApi(client: Pick<ReturnType<typeof workbenchClient>, "send" | "url">) {
  const change = async (suffix: string, body: object) => {
    const response = await client.send(client.url(`board/${suffix}`), { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })
    return boardSchema.parse(await response.json())
  }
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
  }
}

/** The card as it is now, when `error` refused an edit made against an older revision. */
export function staleCard(error: unknown): BoardCard | null {
  if (!(error instanceof WorkbenchError) || error.status !== STALE_STATUS) return null
  const stale = staleSchema.safeParse(error.body)
  return stale.success ? stale.data.current : null
}
