import { expect, test } from "bun:test"

import { linkedNode } from "@/chat/machine/fixtures"
import { HUB_PATH, NODES_PATH, type LinkedNode } from "@/nodes/api"
import { createAppStore, hubName, listedNodes, THIS_SERVER, type AppStore, type ServerInfo, type StoreDeps } from "@/store"
import { TEST_PAGE } from "@/test/page"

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
