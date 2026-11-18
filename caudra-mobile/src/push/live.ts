import { z } from "zod"
import { createStore } from "zustand/vanilla"

import type { Send } from "@/lib/api"

import type { LiveFollow, PendingUnfollow } from "../../modules/push"

export const FOLLOWS_PATH = "/api/devices/self/follows"
const REQUEST_TIMEOUT_MS = 15_000
/** How long a prompt waits for its follow before it goes anyway, so a slow server never holds the message. */
export const FOLLOW_WAIT_MS = 3_000
const CONFLICT = 412
const NOT_FOUND = 404
const TOO_MANY = "too_many_follows"
export const TOO_MANY_TEXT = "This phone already shows live progress for 8 sessions. Unpin one, then try again."

/** What the live card needs from the native module. */
export interface LiveNative {
  armFollow(instance: string, node: string, session: string, gen: number): void
  disarmFollow(instance: string, node: string, session: string): void
  follows(instance: string): LiveFollow[]
}

export interface LiveDeps {
  instance: string
  request: Send
  native: LiveNative
}

const followReply = z.object({ generation: z.number() })
const followsReply = z.object({ follows: z.array(z.object({ node: z.string(), session: z.string(), generation: z.number() })) })
const refusal = z.object({ reason: z.string() })

export function followKey(node: string, session: string): string {
  return `${node}/${session}`
}

export function followPath(node: string, session: string, generation?: number): string {
  const path = `${FOLLOWS_PATH}/${encodeURIComponent(node)}/${encodeURIComponent(session)}`
  return generation === undefined ? path : `${path}?generation=${generation}`
}

/** Whether the server refused a follow because this phone holds too many. */
export function tooManyFollows(error: unknown): boolean {
  if (!(error instanceof Error)) return false
  try {
    return refusal.safeParse(JSON.parse(error.message)).data?.reason === TOO_MANY
  } catch {
    return false
  }
}

function refusedStatus(error: unknown): number | undefined {
  return error instanceof Error && "status" in error && typeof error.status === "number" ? error.status : undefined
}

/**
 * One server's live card follows. The server gives each follow a generation, and the native
 * module shows a live push only for the generation it was armed with, so every change runs in
 * order through one queue.
 */
export function createLive({ instance, request, native }: LiveDeps) {
  const followed = createStore<Record<string, number>>(() =>
    Object.fromEntries(native.follows(instance).map(({ node, session, gen }) => [followKey(node, session), gen])))
  let work: Promise<unknown> = Promise.resolve()

  function enqueue<T>(run: () => Promise<T>): Promise<T> {
    const pending = work.then(run)
    work = pending.catch(() => undefined)
    return pending
  }

  function send(path: string, init?: RequestInit) {
    return request(path, { ...init, signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS) })
  }

  function forget(key: string, generation?: number) {
    const { [key]: held, ...rest } = followed.getState()
    if (held !== undefined && (generation === undefined || held <= generation)) followed.setState(rest, true)
  }

  async function remove(node: string, session: string, generation?: number) {
    await send(followPath(node, session, generation), { method: "DELETE" }).catch((error: unknown) => {
      if (refusedStatus(error) !== CONFLICT) throw error
    })
  }

  return {
    followed,
    /** Follows a session, arming the card before the server answers so its first push is not lost. */
    follow(node: string, session: string) {
      return enqueue(async () => {
        const key = followKey(node, session)
        const before = followed.getState()[key]
        native.armFollow(instance, node, session, 0)
        try {
          const response = await send(followPath(node, session), { method: "PUT" })
          const { generation } = followReply.parse(await response.json())
          native.armFollow(instance, node, session, generation)
          followed.setState({ [key]: generation })
        } catch (error) {
          if (before === undefined) native.disarmFollow(instance, node, session)
          throw error
        }
      })
    },
    unfollow(node: string, session: string) {
      return enqueue(async () => {
        const key = followKey(node, session)
        const generation = followed.getState()[key]
        native.disarmFollow(instance, node, session)
        forget(key)
        await remove(node, session, generation)
      })
    },
    /** The card ended or was dismissed natively, which already forgot it. */
    ended(node: string, session: string) {
      forget(followKey(node, session))
    },
    /** Sends the unfollows of cards dismissed while JavaScript did not run. */
    flush(pending: PendingUnfollow[]) {
      return enqueue(async () => {
        for (const { node, session, gen } of pending) {
          forget(followKey(node, session), gen)
          await remove(node, session, gen).catch((error: unknown) => console.warn("Caudra could not unpin a live card", error))
        }
      })
    },
    /** Matches this phone's follows with the server's, which drops them all when it restarts. A server too old to know follows holds none. */
    reconcile() {
      return enqueue(async () => {
        const follows = await send(FOLLOWS_PATH).then(
          async (response) => followsReply.parse(await response.json()).follows,
          (error: unknown) => {
            if (refusedStatus(error) === NOT_FOUND) return []
            throw error
          }
        )
        const local = new Map(native.follows(instance).map((item) => [followKey(item.node, item.session), item]))
        const held: Record<string, number> = {}
        for (const { node, session, generation } of follows) {
          const key = followKey(node, session)
          if (local.has(key)) {
            native.armFollow(instance, node, session, generation)
            held[key] = generation
          } else {
            await remove(node, session, generation)
          }
        }
        for (const [key, { node, session }] of local) {
          if (!(key in held)) native.disarmFollow(instance, node, session)
        }
        followed.setState(held, true)
      })
    },
  }
}

export type Live = ReturnType<typeof createLive>

/** Waits for `follow` at most `ms`, and never fails: a prompt goes out whether its card could be set up or not. */
export async function within(follow: Promise<unknown>, ms = FOLLOW_WAIT_MS): Promise<void> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const waited = new Promise<void>((resolve) => { timer = setTimeout(resolve, ms) })
  await Promise.race([follow.catch((error: unknown) => console.warn("Caudra could not follow the session", error)), waited])
  clearTimeout(timer)
}
