import { act } from "react"
import { afterEach, expect, test } from "bun:test"

import { AskCard } from "#web/chat/ask-card"
import { LONE_SEAT, SEAT_SESSION, seatSession } from "#web/test/seat"
import { buttonNamed, click, flush, mount, shows, testId, testIds, unmount } from "#web/test/spaces"
import { PERMISSIONS_OPTION } from "@/acp/wire"
import type { Ask } from "@/chat/types"
import type { Mode, SpaceId, SpacesView } from "@/spaces/api"
import { noNewTool, NOT_NOW, REVIEW_LIMITS } from "@/spaces/text"
import { activityPath, CLIENT, NOTHING_DONE, spacesHub, TEST_SPACES } from "@/test/spaces"

const PROMPT: Ask = { kind: "permission", requestId: 1, toolCall: { toolCallId: "call", title: "Run make" }, options: [] }
const FORM: Ask = { kind: "form", requestId: 2, message: "Who?", schema: { type: "object", properties: {} } }

afterEach(unmount)

/** Shows `asks` in a chat of `space` with the permission mode `mode`, whose space the server offers to limit. */
async function chat(asks: Ask[], { mode = "ask", space = CLIENT, view = TEST_SPACES }: { mode?: Mode; space?: SpaceId | null; view?: SpacesView } = {}) {
  const hub = spacesHub({ view, activity: { ...NOTHING_DONE, offer: { tools: ["shell"] } } })
  const { store } = await mount(hub, asks.map((ask) => <AskCard key={ask.requestId} ask={ask} answer={() => undefined} seat={LONE_SEAT} />))
  await act(async () => store.setState({
    statuses: { [SEAT_SESSION]: { session: SEAT_SESSION, state: { blocked: "permission" }, subagents: [], more: 0, holder: "server", space } },
    sessions: { [SEAT_SESSION]: { ...seatSession(asks), configOptions: [{ id: PERMISSIONS_OPTION, name: "Permissions", type: "select", currentValue: mode, options: [] }] } },
  }))
  await flush()
  return hub.read.filter((path) => path.endsWith("/activity"))
}

test("a prompt of a chat that asks before each tool tells of the offer of its space until that is put off", async () => {
  await chat([PROMPT])
  const hint = testId("permission-card")!.nextElementSibling!
  expect(hint.textContent).toBe(noNewTool("Client") + REVIEW_LIMITS + NOT_NOW)
  expect(hint.querySelector("a")?.getAttribute("href")).toBe(`/hub/spaces?space=${CLIENT}&tab=activity`)
  await click(buttonNamed(NOT_NOW))
  expect(shows("limits-hint")).toBe(false)
})

test("a chat asks for the offer once, however many prompts it shows", async () => {
  expect(await chat([PROMPT, { ...PROMPT, requestId: 3 }])).toEqual([activityPath(CLIENT)])
  expect(testIds("limits-hint")).toHaveLength(2)
})

test.each<[string, Ask, Parameters<typeof chat>[1]]>([
  ["a chat that asks for nothing", PROMPT, { mode: "yolo" }],
  ["a chat that is in no space yet", PROMPT, { space: null }],
  ["a chat while no space or limit is in use", PROMPT, { view: { ...TEST_SPACES, used: false } }],
  ["a question", FORM, {}],
])("%s shows no hint and asks for no offer", async (_, ask, options) => {
  expect([await chat([ask], options), shows("limits-hint")]).toEqual([[], false])
})
