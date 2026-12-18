import { expect, test } from "bun:test"

import type { AcpEvents } from "@/acp/connection"
import { APPS_OPEN, CLIENT_APPS_OPEN } from "@/acp/wire"
import { announced, fakeAgent } from "@/test/acp"

const APP = "tracker"
const SESSION = "s1"

test.each([
  ["opens apps", true],
  ["cannot open apps", false],
])("a page that %s says so as it initializes", async (_, opens) => {
  const events: Partial<AcpEvents> = opens ? { openApp: () => {} } : {}
  const { channel, firstWrite } = fakeAgent(events, "openApp")
  void channel.initialize().catch(() => {})
  expect(announced(await firstWrite)[CLIENT_APPS_OPEN]).toBe(opens ? true : undefined)
  channel.close()
})

test("the agent's apps.open opens the app for its session, and a name no app can have opens nothing", async () => {
  const { promise: opened, resolve } = Promise.withResolvers<[string, string]>()
  const { channel, send } = fakeAgent({ openApp: (app, session) => resolve([app, session]) }, "openApp")
  send({ jsonrpc: "2.0", method: APPS_OPEN, params: { sessionId: SESSION, name: "Not An App" } })
  send({ jsonrpc: "2.0", method: APPS_OPEN, params: { sessionId: SESSION, name: APP } })
  expect(await opened).toEqual([APP, SESSION])
  channel.close()
})
