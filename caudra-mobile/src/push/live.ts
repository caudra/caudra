import { z } from "zod"
import { createStore } from "zustand/vanilla"

import type { Send } from "@/lib/api"

import type { LiveFollow, PendingUnfollow } from "../../modules/push"

export const FOLLOWS_PATH = "/api/devices/self/follows"
const REQUEST_TIMEOUT_MS = 15_000
/** How long a prompt waits for its follow before it goes anyway, so a slow server never holds the message. */
export const FOLLOW_WAIT_MS = 3_000
const NOT_FOUND = 404
const PUSH_OFF = 409
const NEWER_FOLLOW = 412
/** Answers that leave nothing to unfollow: no such route or follow, push turned off, or a newer follow kept. */
const NOTHING_TO_UNFOLLOW = new Set([NOT_FOUND, PUSH_OFF, NEWER_FOLLOW])
const TOO_MANY = "too_many_follows"
export const TOO_MANY_TEXT = "This phone already shows live progress for 8 sessions. Unpin one, then try again."

/** What the live card needs from the native module. */
export interface LiveNative {
  armFollow(instance: string, node: string, session: string, gen: number): void
  disarmFollow(instance: string, node: string, session: string): void
  follows(instance: string): LiveFollow[]
  acknowledgeUnfollow(instance: string, node: string, session: string, gen: number): void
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

function unfollowKey({ node, session, gen }: PendingUnfollow): string {
  return `${followKey(node, session)}/${gen}`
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
  /** Unfollows queued or on their way, so a second flush before the first ends sends none twice. */
  const sending = new Set<string>()

  /** Changes queued or running. */
  let queued = 0

  function enqueue<T>(run: () => Promise<T>): Promise<T> {
    queued++
    const pending = work.then(run).finally(() => queued--)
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

  async function followNow(node: string, session: string) {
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
  }

  async function remove(node: string, session: string, generation?: number) {
    await send(followPath(node, session, generation), { method: "DELETE" }).catch((error: unknown) => {
      if (!NOTHING_TO_UNFOLLOW.has(refusedStatus(error) ?? 0)) throw error
    })
  }

  return {
    followed,
    /**
     * Follows a session, arming the card before the server answers so its first push is not lost. A prompt waits on
     * it, so behind a busy queue it goes out at once, and again in turn so what ran meanwhile cannot undo it.
     */
    follow(node: string, session: string) {
      if (queued === 0) return enqueue(() => followNow(node, session))
      const now = followNow(node, session)
      void enqueue(() => followNow(node, session)).catch((error: unknown) => console.warn("Caudra could not follow the session", error))
      return now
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
    /** The card of follow `generation` ended or was dismissed natively, which already forgot it; a newer follow stays. */
    ended(node: string, session: string, generation: number) {
      forget(followKey(node, session), generation)
    },
    /**
     * Sends the unfollows of dismissed cards, acknowledging each to the native queue once the server took it. One
     * that fails stays queued with those after it, for the next try.
     */
    flush(pending: PendingUnfollow[]) {
      const fresh = pending.filter((item) => !sending.has(unfollowKey(item)))
      for (const item of fresh) sending.add(unfollowKey(item))
      return enqueue(async () => {
        try {
          for (const { node, session, gen } of fresh) {
            forget(followKey(node, session), gen)
            await remove(node, session, gen)
            native.acknowledgeUnfollow(instance, node, session, gen)
          }
        } catch (error) {
          console.warn("Caudra could not unpin a live card", error)
        } finally {
          for (const item of fresh) sending.delete(unfollowKey(item))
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
