import { expect, test } from "bun:test"

import { computersPath } from "@/computers/api"
import { UPDATE_GONE, UPDATE_PROTOCOL, updatesPath, type UpdateJob } from "@/computers/updates"
import { SELF_NODE } from "@/lib/node"
import { TEST_PAGE } from "@/test/page"
import { createAppStore, isComputerRefusal, nodeUpdate, type TokenStorage } from "@/store"

const PATH = updatesPath(SELF_NODE)
const CONFLICT = 409
const NOT_FOUND = 404
const RUNNING = { error: "an update is running already. Wait for it to end or cancel it", reason: "invalid" }
const GONE = { error: "this update ended a while ago and is no longer listed", reason: "invalid" }
const storage: TokenStorage = { getItem: () => null, setItem: () => {}, removeItem: () => {} }

function job(id: number, finished: boolean): UpdateJob {
  const target = { id: "cmp_dev", name: "dev", template: false, running: true, linked: [] }
  return { protocol: UPDATE_PROTOCOL, job: id, finished, logs: true, items: [{ target, progress: null, result: finished ? { result: "updated" } : null, restarted: [], followers: [] }], skipped: [], nodes: [] }
}

/** A store whose node answers each update action from `answers`, and the actions it was sent. */
function store(answers: Record<string, Response[]>) {
  const sent: string[] = []
  const app = createAppStore({
    page: TEST_PAGE,
    fetch: (input, init) => {
      const path = String(input)
      if (path === PATH) {
        const { action } = JSON.parse(String(init?.body)) as { action: string }
        sent.push(action)
        return Promise.resolve(answers[action]!.shift()!)
      }
      if (path === computersPath()) return Promise.resolve(Response.json([]))
      return new Promise<Response>(() => undefined)
    },
    storage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  return { app, sent }
}

test("a start refused while another update runs shows the running one instead", async () => {
  const running = job(4, false)
  const { app, sent } = store({ start: [Response.json(RUNNING, { status: CONFLICT })], list: [Response.json({ jobs: [job(3, true), running] })] })
  expect(await app.getState().startComputerUpdate(SELF_NODE, ["dev"])).toEqual(running)
  expect(nodeUpdate(app.getState(), SELF_NODE)?.job).toEqual(running)
  expect(sent).toEqual(["start", "list"])
})

test("a start refused with no update running says why and shows nothing", async () => {
  const { app } = store({ start: [Response.json(RUNNING, { status: CONFLICT })], list: [Response.json({ jobs: [job(3, true)] })] })
  const answer = await app.getState().startComputerUpdate(SELF_NODE, null)
  expect(isComputerRefusal(answer) && answer.error).toBe(RUNNING.error)
  expect(nodeUpdate(app.getState(), SELF_NODE)).toBeNull()
})

test("a page that opens attaches to the running update, never to one that ended, and keeps a job it shows", async () => {
  const ended = store({ list: [Response.json({ jobs: [job(1, true)] })] })
  await ended.app.getState().attachComputerUpdate(SELF_NODE)
  expect(nodeUpdate(ended.app.getState(), SELF_NODE)).toBeNull()

  const running = job(2, false)
  const { app, sent } = store({ list: [Response.json({ jobs: [running] })], start: [Response.json(job(5, false))] })
  await app.getState().attachComputerUpdate(SELF_NODE)
  expect(nodeUpdate(app.getState(), SELF_NODE)?.job).toEqual(running)
  await app.getState().attachComputerUpdate(SELF_NODE)
  expect(sent).toEqual(["list"])
})

test("a job the node no longer lists ends with a reason, so the page stops reading it", async () => {
  const { app } = store({ start: [Response.json(job(1, false))], status: [Response.json(GONE, { status: NOT_FOUND })] })
  await app.getState().startComputerUpdate(SELF_NODE, null)
  await app.getState().readComputerUpdate(SELF_NODE)
  const shown = nodeUpdate(app.getState(), SELF_NODE)
  expect(shown?.job.finished).toBe(true)
  expect(shown?.error?.error).toBe(UPDATE_GONE)
})
