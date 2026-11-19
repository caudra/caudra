import { z } from "zod"

import { Refused, signedIn } from "@/lib/api"
import type { NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"

export const SEEN_PATH = "/api/devices/self/seen"
const NOT_FOUND = 404

/** When this device signed in, and when any signed-in device last looked at
 * each session, by session id, all in Unix milliseconds. */
export interface Looked {
  since: number
  at: Record<string, number>
}

const seenReplySchema = z.object({
  since: z.number(),
  seen: z.array(z.object({ node: z.string(), session: z.string(), at: z.number() })),
})
const lookReplySchema = z.object({ at: z.number() })

export function lookPath(node: NodeId, session: string): string {
  return `${SEEN_PATH}/${encodeURIComponent(node)}/${encodeURIComponent(session)}`
}

/** A server too old to keep looks answers their routes with 404. */
export function keepsNoLooks(error: unknown): boolean {
  return error instanceof Refused && error.status === NOT_FOUND
}

export interface SeenApi {
  list: () => Promise<Looked>
  /** Tells the server this device looked at the session now, and answers when that was. */
  look: (node: NodeId, session: string) => Promise<number>
}

export function seenApi(fetch: Fetch, storage: TokenStorage): SeenApi {
  const send = signedIn(fetch, storage)
  return {
    list: async () => {
      const reply = seenReplySchema.parse(await (await send(SEEN_PATH)).json())
      return { since: reply.since, at: Object.fromEntries(reply.seen.map((seen) => [seen.session, seen.at])) }
    },
    look: async (node, session) => lookReplySchema.parse(await (await send(lookPath(node, session), { method: "PUT" })).json()).at,
  }
}
