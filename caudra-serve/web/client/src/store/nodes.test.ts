import { expect, test } from "bun:test"

import { HUB_PATH } from "@/nodes/api"
import { createAppStore, hubName, THIS_SERVER, type AppStore, type ServerInfo } from "@/store"
import { TEST_PAGE } from "@/test/page"

const HOST = "build-box"
const CHOSEN = "Studio"
const REFUSAL = "A name needs 1 to 64 characters, not all spaces, with no control characters"
const UNPROCESSABLE = 422
const INFO: ServerInfo = { version: "0.3.0", pid: 1, started_at: "2026-11-24T00:00:00Z", ephemeral: false, host: HOST }

interface Sent {
  path: string
  method: string | undefined
  body: unknown
}

function store(answer: (body: { label: string | null }) => Response, sent: Sent[] = []): AppStore {
  const app = createAppStore({
    fetch: async (path, init) => {
      const body = JSON.parse(String(init?.body)) as { label: string | null }
      sent.push({ path, method: init?.method, body })
      return answer(body)
    },
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
    page: TEST_PAGE,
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

test("a name the hub refuses is named in nodesError and changes nothing", async () => {
  const app = store(() => new Response(REFUSAL, { status: UNPROCESSABLE }))

  expect(await app.getState().renameHub(" ")).toBe(false)

  expect(app.getState().nodesError).toBe(REFUSAL)
  expect(app.getState().info).toEqual(INFO)
})
