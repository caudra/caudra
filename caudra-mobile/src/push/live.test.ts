import { describe, expect, test } from "bun:test"

import { Refused } from "@/lib/api"

import { createLive, followKey, followPath, FOLLOWS_PATH, tooManyFollows, within, type LiveNative } from "./live"

const SERVER = "server-1"
const NODE = "self"
const SESSION = "0190abcd"
const OTHER = "0190ffff"
const GENERATION = 1_795_000_000_100
const TOO_MANY = JSON.stringify({ reason: "too_many_follows", message: "a device follows at most 8 sessions at once" })
const NEWER = "A newer follow holds this session, so it was kept"
const CONFLICT = 409
const PRECONDITION_FAILED = 412
const NOT_FOUND = 404
const NOT_FOUND_TEXT = "Not Found"

type Reply = (path: string, init?: RequestInit) => Response | Promise<Response>

function setup(reply: Reply, local: { node: string; session: string; gen: number }[] = []) {
  const calls: string[] = []
  const requests: { path: string; method: string }[] = []
  const records = new Map(local.map((item) => [followKey(item.node, item.session), item]))
  const native: LiveNative = {
    armFollow: (_instance, node, session, gen) => {
      calls.push(`arm ${session} ${gen}`)
      const key = followKey(node, session)
      records.set(key, { node, session, gen: Math.max(records.get(key)?.gen ?? 0, gen) })
    },
    disarmFollow: (_instance, node, session) => {
      calls.push(`disarm ${session}`)
      records.delete(followKey(node, session))
    },
    follows: () => [...records.values()],
  }
  const live = createLive({
    instance: SERVER,
    native,
    request: async (path, init) => {
      requests.push({ path, method: init?.method ?? "GET" })
      return reply(path, init)
    },
  })
  return { live, calls, requests, records }
}

describe("live card follows", () => {
  test("arms the card before the server answers, then with the generation it gave", async () => {
    const { live, calls, requests } = setup(() => Response.json({ generation: GENERATION }))
    await live.follow(NODE, SESSION)
    expect(calls).toEqual([`arm ${SESSION} 0`, `arm ${SESSION} ${GENERATION}`])
    expect(requests).toEqual([{ path: followPath(NODE, SESSION), method: "PUT" }])
    expect(live.followed.getState()).toEqual({ [followKey(NODE, SESSION)]: GENERATION })
  })

  test("a refused follow disarms the card and says why", async () => {
    const { live, calls } = setup(() => { throw new Refused(TOO_MANY, CONFLICT) })
    const error = await live.follow(NODE, SESSION).catch((caught: unknown) => caught)
    expect(tooManyFollows(error)).toBe(true)
    expect(calls).toEqual([`arm ${SESSION} 0`, `disarm ${SESSION}`])
    expect(live.followed.getState()).toEqual({})
  })

  test("a failed follow again keeps the follow already held", async () => {
    const { live, calls } = setup(() => { throw new Error("offline") }, [{ node: NODE, session: SESSION, gen: GENERATION }])
    await live.follow(NODE, SESSION).catch(() => undefined)
    expect(calls).toEqual([`arm ${SESSION} 0`])
    expect(live.followed.getState()).toEqual({ [followKey(NODE, SESSION)]: GENERATION })
  })

  test("unpinning disarms first and unfollows only its own generation", async () => {
    const { live, calls, requests } = setup(() => { throw new Refused(NEWER, PRECONDITION_FAILED) }, [{ node: NODE, session: SESSION, gen: GENERATION }])
    await live.unfollow(NODE, SESSION)
    expect(calls).toEqual([`disarm ${SESSION}`])
    expect(requests).toEqual([{ path: followPath(NODE, SESSION, GENERATION), method: "DELETE" }])
    expect(live.followed.getState()).toEqual({})
  })

  test("sends the unfollows of cards dismissed while the app was stopped, keeping newer follows", async () => {
    const { live, requests } = setup(() => new Response(null, { status: 204 }), [
      { node: NODE, session: SESSION, gen: GENERATION },
      { node: NODE, session: OTHER, gen: GENERATION + 1 },
    ])
    await live.flush([
      { instance: SERVER, node: NODE, session: SESSION, gen: GENERATION },
      { instance: SERVER, node: NODE, session: OTHER, gen: GENERATION },
    ])
    expect(requests.map(({ path }) => path)).toEqual([followPath(NODE, SESSION, GENERATION), followPath(NODE, OTHER, GENERATION)])
    expect(live.followed.getState()).toEqual({ [followKey(NODE, OTHER)]: GENERATION + 1 })
  })

  test("matches the server's follows: forgets what it dropped and unfollows what the phone no longer shows", async () => {
    const third = "0190eeee"
    const { live, calls, requests } = setup((path) => path === FOLLOWS_PATH
      ? Response.json({ follows: [{ node: NODE, session: SESSION, generation: GENERATION + 5 }, { node: NODE, session: third, generation: GENERATION }] })
      : new Response(null, { status: 204 }), [
      { node: NODE, session: SESSION, gen: GENERATION },
      { node: NODE, session: OTHER, gen: GENERATION },
    ])
    await live.reconcile()
    expect(calls).toEqual([`arm ${SESSION} ${GENERATION + 5}`, `disarm ${OTHER}`])
    expect(requests.at(-1)).toEqual({ path: followPath(NODE, third, GENERATION), method: "DELETE" })
    expect(live.followed.getState()).toEqual({ [followKey(NODE, SESSION)]: GENERATION + 5 })
  })

  test("a server too old to know follows holds none, so the phone disarms its cards without a failure", async () => {
    const { live, calls } = setup(() => { throw new Refused(NOT_FOUND_TEXT, NOT_FOUND) }, [{ node: NODE, session: SESSION, gen: GENERATION }])
    await live.reconcile()
    expect(calls).toEqual([`disarm ${SESSION}`])
    expect(live.followed.getState()).toEqual({})
  })

  test("a reconcile that fails otherwise keeps the phone's cards", async () => {
    const { live, calls } = setup(() => { throw new Error("offline") }, [{ node: NODE, session: SESSION, gen: GENERATION }])
    await expect(live.reconcile()).rejects.toThrow("offline")
    expect(calls).toEqual([])
    expect(live.followed.getState()).toEqual({ [followKey(NODE, SESSION)]: GENERATION })
  })

  test("a prompt waits a bounded time for its follow and never fails for it", async () => {
    await within(new Promise(() => undefined), 1)
    await within(Promise.reject(new Error("offline")))
  })
})
