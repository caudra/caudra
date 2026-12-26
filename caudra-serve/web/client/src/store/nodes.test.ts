import { expect, test } from "bun:test"

import { linkedNode } from "@/chat/machine/fixtures"
import { SELF_NODE } from "@/lib/node"
import { HUB_PATH, NODES_PATH, type LinkedNode } from "@/nodes/api"
import { createAppStore, followsSpaces, hubName, listedNodes, newSessionRefusal, OFFLINE, THIS_SERVER, type AppStore, type ServerInfo, type StoreDeps } from "@/store"
import type { NodeListing } from "@/store/nodes"
import { TEST_PAGE } from "@/test/page"
import { testMachine } from "@/test/spaces"

const HOST = "build-box"
const CHOSEN = "Studio"
const REFUSAL = "A name needs 1 to 64 characters, not all spaces, with no control characters"
const UNPROCESSABLE = 422
const INFO: ServerInfo = { version: "0.3.0", pid: 1, started_at: "2026-11-24T00:00:00Z", ephemeral: false, host: HOST }

const STORE_DEPS: StoreDeps = {
  fetch: () => new Promise(() => undefined),
  storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
  openSocket: () => new Promise(() => undefined),
  route: { read: () => null, write: () => undefined },
  schedule: (flush) => queueMicrotask(flush),
  newPromptId: () => crypto.randomUUID(),
  setTimeout: () => () => undefined,
  page: TEST_PAGE,
}

interface Sent {
  path: string
  method: string | undefined
  body: unknown
}

const settled = () => new Promise((resolve) => setTimeout(resolve, 0))

function store(answer: (body: { label: string | null }) => Response, sent: Sent[] = []): AppStore {
  const app = createAppStore({
    ...STORE_DEPS,
    fetch: async (path, init) => {
      const body = JSON.parse(String(init?.body)) as { label: string | null }
      sent.push({ path, method: init?.method, body })
      return answer(body)
    },
  })
  app.setState({ info: INFO })
  return app
}

test.each<[string, ServerInfo | null, string]>([
  ["the name it goes by", { ...INFO, name: CHOSEN }, CHOSEN],
  ["its host name from a server too old to name itself", INFO, HOST],
  ["a placeholder before the server answered", null, THIS_SERVER],
])("the hub is named by %s", (_, info, expected) => {
  expect(hubName({ info })).toBe(expected)
})

test.each<[string, string | null, string | null]>([
  ["a trimmed name", `  ${CHOSEN} `, CHOSEN],
  ["null for the host name", null, null],
])("renaming the hub sends %s and keeps the info the server answers", async (_, label, sentLabel) => {
  const sent: Sent[] = []
  const app = store((body) => Response.json({ ...INFO, name: body.label ?? HOST }), sent)

  expect(await app.getState().renameHub(label)).toBe(true)

  expect(sent).toEqual([{ path: HUB_PATH, method: "PATCH", body: { label: sentLabel } }])
  expect(hubName(app.getState())).toBe(sentLabel ?? HOST)
  expect(app.getState().nodesError).toBeNull()
})

test("a listing a later one outdated resolves only once the later one answered", async () => {
  const answers: ((nodes: LinkedNode[]) => void)[] = []
  const app = createAppStore({
    ...STORE_DEPS,
    fetch: (path) => {
      expect(path).toBe(NODES_PATH)
      return new Promise((resolve) => answers.push((nodes) => resolve(Response.json(nodes))))
    },
  })
  let earlierDone = false
  const earlier = app.getState().refreshNodes().then(() => { earlierDone = true })
  const later = app.getState().refreshNodes()

  answers[0]!([])
  await settled()
  expect(earlierDone).toBe(false)
  answers[1]!([linkedNode()])
  await Promise.all([earlier, later])

  expect(listedNodes(app.getState())).toEqual([linkedNode()])
})

test("a name the hub refuses is named in nodesError and changes nothing", async () => {
  const app = store(() => new Response(REFUSAL, { status: UNPROCESSABLE }))

  expect(await app.getState().renameHub(" ")).toBe(false)

  expect(app.getState().nodesError).toBe(REFUSAL)
  expect(app.getState().info).toEqual(INFO)
})

const APPLIED = { confirmed: 12, blocked: null }
const BLOCKED = "Update Caudra on gpu so that agents can work there."

test.each<[string, Partial<LinkedNode>, string | null]>([
  ["a machine that applies the spaces", { spaces: APPLIED }, null],
  ["a machine that does not", { spaces: { confirmed: null, blocked: BLOCKED } }, BLOCKED],
  ["a machine that is offline", { online: false, spaces: APPLIED }, OFFLINE],
])("why %s starts no session", (_, machine, refusal) => {
  expect(newSessionRefusal(testMachine(["ask"], machine))).toBe(refusal)
})

test.each<[string, Partial<LinkedNode>, boolean]>([
  ["a process of this machine", { kind: "local", spaces: null }, true],
  ["a machine that applies them", { spaces: APPLIED }, true],
  ["a machine with spaces of its own", { spaces: { confirmed: null, blocked: "gpu has spaces of its own." } }, false],
  ["a machine that is offline, whatever it applied before", { online: false, spaces: APPLIED }, false],
  ["a machine that was told of none", { spaces: null }, false],
])("whether the spaces of this server hold on %s", (_, machine, holds) => {
  const node = testMachine([], machine)
  expect(followsSpaces({ nodeListing: { kind: "listed", nodes: [node] } }, node.id)).toBe(holds)
})

test.each<[NodeListing | null]>([[null], [{ kind: "listed", nodes: [] }]])("the spaces of this server hold on it, and not on a machine missing from %j", (nodeListing) => {
  expect([followsSpaces({ nodeListing }, SELF_NODE), followsSpaces({ nodeListing }, testMachine([]).id)]).toEqual([true, false])
})
