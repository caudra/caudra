import { act } from "react"
import { afterEach, expect, test } from "bun:test"

import { AttentionSeat } from "#web/chat/attention-seat"
import { SEAT_SESSION, seatSession } from "#web/test/seat"
import { buttonNamed, click, flush, mount, press, shows, testId, testIds, unmount } from "#web/test/spaces"
import type { AskAnswer } from "@/acp/connection"
import { PERMISSIONS_OPTION } from "@/acp/wire"
import type { Ask } from "@/chat/types"
import type { Mode, SpaceId, SpacesView } from "@/spaces/api"
import { noNewTool, NOT_NOW, REVIEW_LIMITS } from "@/spaces/text"
import { activityPath, CLIENT, NEW_SPACE, NOTHING_DONE, spacesHub, TEST_SPACES, TWO_RELEASES } from "@/test/spaces"

const PROMPT: Ask = { kind: "permission", requestId: 1, toolCall: { toolCallId: "call", title: "Run make" }, options: [{ optionId: "allow", name: "Allow once", kind: "allow_once" }] }
const FORM: Ask = { kind: "form", requestId: 2, message: "Who?", schema: { type: "object", properties: {} } }

afterEach(unmount)

/** Shows `asks` in a chat of `space` with the permission mode `mode`, whose space the server offers to limit. Tells what was
 * asked for and answered. */
async function chat(asks: Ask[], { mode = "ask", space = CLIENT, view = TEST_SPACES }: { mode?: Mode; space?: SpaceId | null; view?: SpacesView } = {}) {
  const hub = spacesHub({ view, activity: { ...NOTHING_DONE, offer: { tools: ["shell"] } } })
  const answers: AskAnswer[] = []
  const { store } = await mount(hub, <AttentionSeat sessionId={SEAT_SESSION} asks={asks} subagents={[]} items={{}} answer={(_, answer) => void answers.push(answer)} />)
  await act(async () => store.setState({
    statuses: { [SEAT_SESSION]: { session: SEAT_SESSION, state: { blocked: "permission" }, subagents: [], more: 0, holder: "server", space } },
    sessions: { [SEAT_SESSION]: { ...seatSession(asks), configOptions: [{ id: PERMISSIONS_OPTION, name: "Permissions", type: "select", currentValue: mode, options: [] }] } },
  }))
  await flush()
  return { asked: hub.read.filter((path) => path.endsWith("/activity")), answers }
}

test("a prompt of a chat that asks before each tool tells of the offer of its space until that is put off", async () => {
  await chat([PROMPT])
  const hint = testId("permission-card")!.nextElementSibling!
  expect(hint.textContent).toBe(noNewTool("Client") + REVIEW_LIMITS + NOT_NOW)
  expect(hint.querySelector("a")?.getAttribute("href")).toBe(`/hub/spaces?space=${CLIENT}&tab=activity`)
  await click(buttonNamed(NOT_NOW))
  expect(shows("limits-hint")).toBe(false)
})

test("the hint tells two spaces of one name apart", async () => {
  await chat([PROMPT], { space: NEW_SPACE, view: TWO_RELEASES })
  expect(testId("limits-hint")?.textContent).toStartWith(noNewTool("Client/Release"))
})

test("once the offer is put off, a digit answers the prompt, whose text takes no focus from a later click", async () => {
  const { answers } = await chat([PROMPT])
  const question = testId("permission-card")!.closest<HTMLElement>("[data-shown]")!
  await click(buttonNamed(NOT_NOW))
  await press(document.activeElement as HTMLElement, "1")
  expect(answers).toEqual([{ outcome: { outcome: "selected", optionId: "allow" } }])
  act(() => question.blur())
  expect(question.hasAttribute("tabindex")).toBe(false)
})

test("a chat asks for the offer once, however many prompts it shows", async () => {
  expect((await chat([PROMPT, { ...PROMPT, requestId: 3 }])).asked).toEqual([activityPath(CLIENT)])
  expect(testIds("limits-hint")).toHaveLength(2)
})

test.each<[string, Ask, Parameters<typeof chat>[1]]>([
  ["a chat that asks for nothing", PROMPT, { mode: "yolo" }],
  ["a chat that is in no space yet", PROMPT, { space: null }],
  ["a chat while no space or limit is in use", PROMPT, { view: { ...TEST_SPACES, used: false } }],
  ["a question", FORM, {}],
])("%s shows no hint and asks for no offer", async (_, ask, options) => {
  expect([(await chat([ask], options)).asked, shows("limits-hint")]).toEqual([[], false])
})
