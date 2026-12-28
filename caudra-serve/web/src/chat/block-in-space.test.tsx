import { act } from "react"
import { afterEach, expect, test } from "bun:test"

import { LimitQuestionHost } from "#web/App"
import { AttentionSeat } from "#web/chat/attention-seat"
import "#web/spaces/refusal-card"
import { SEAT_SESSION, seatSession } from "#web/test/seat"
import { buttonNamed, click, flush, mount, press, saveButton, shows, testId, testIds, toastsSaid, unmount } from "#web/test/spaces"
import type { AskAnswer } from "@/acp/connection"
import type { Ask } from "@/chat/types"
import { SELF_NODE } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { SPACES_PATH, type SpacesView } from "@/spaces/api"
import { CANCEL } from "@/spaces/text"
import { useApp } from "@/store"
import { refused, RELEASE, saves, spacesHub, TEST_SPACES, testMachine, TWO_RELEASES, type SpacesHub } from "@/test/spaces"

const TOOL = "computer:exec"
const ALLOW = { optionId: "yes", name: "Allow once", kind: "allow_once" } as const
const REJECT = { optionId: "no", name: "Reject once", kind: "reject_once" } as const
const NEVER = { optionId: "never", name: "Reject exact call for project", kind: "reject_always" } as const
const REJECTED: AskAnswer = { outcome: { outcome: "selected", optionId: REJECT.optionId } }
const GPU = testMachine([], { spaces: { confirmed: 12, blocked: null } })

type Prompt = Extract<Ask, { kind: "permission" }>
const prompt = (spaceBlock: unknown = { space: RELEASE, path: "Caudra/Release", tool: TOOL }, options: Prompt["options"] = [ALLOW, REJECT, NEVER]): Prompt => ({
  kind: "permission", requestId: 1, toolCall: { toolCallId: "call", title: "Run make", _meta: { caudra: { spaceBlock } } }, options,
})

afterEach(unmount)

function Seat({ answer }: { answer: (answer: AskAnswer) => void }) {
  const asks = useApp((state) => state.sessions[SEAT_SESSION]?.asks) ?? []
  return <AttentionSeat sessionId={SEAT_SESSION} asks={asks} subagents={[]} items={{}} answer={(_, given) => answer(given)} />
}

/** Shows `ask` in a chat on `machine`, or on that of the server, and keeps its answers. */
async function chat(hub: SpacesHub, ask = prompt(), machine: LinkedNode | null = null) {
  const answers: AskAnswer[] = []
  const { store } = await mount(hub, <><Seat answer={(answer) => void answers.push(answer)} /><LimitQuestionHost /></>, { nodes: machine ? [machine] : [] })
  const shows = async (asks: Ask[]) => {
    await act(async () => store.setState({ sessions: { [SEAT_SESSION]: { ...seatSession(asks), node: machine?.id ?? SELF_NODE } } }))
    await flush()
  }
  await shows([ask])
  return { answers, shows }
}

test.each<[string, LinkedNode | null]>([
  ["this machine", null],
  ["a machine that follows the spaces of this server", GPU],
])("a question on %s blocks its tool in the space, and rejects the call only once that is saved", async (_, machine) => {
  const toasts = toastsSaid()
  const hub = spacesHub({ write: saves(RELEASE) })
  const { answers } = await chat(hub, prompt(), machine)
  const button = testId("ask-block")
  expect([button?.textContent, button?.getAttribute("title"), button?.previousElementSibling?.textContent]).toEqual(["Block in Release", "Block in Release", NEVER.name])

  await click(button)
  expect([testId("space-allow")!.querySelector("h2")!.textContent, answers]).toEqual(["Block computer:exec in Caudra/Release?", []])
  await click(saveButton())
  const request = { method: "POST", path: `${SPACES_PATH}/${RELEASE}/block`, revision: '"12"', body: { part: "tool", item: TOOL } }
  expect(hub.sent).toEqual([{ ...request, preview: true }, { ...request, preview: false }])
  expect([toasts(), answers, shows("space-allow")]).toEqual([[["Release blocks computer:exec now.", true]], [REJECTED], false])
})

test("the call waits on when the user leaves the question about the space, or when that cannot be saved", async () => {
  const hub = spacesHub()
  const { answers } = await chat(hub)
  await click(testId("ask-block"))
  await click(buttonNamed(CANCEL))
  expect([shows("space-allow"), shows("ask-block"), answers]).toEqual([false, true, []])

  await click(testId("ask-block"))
  hub.write = () => refused(500, { error: "The disk is full.", kind: "internal" })
  await click(saveButton())
  expect([testId("space-edit-failed")?.textContent, answers]).toEqual(["The disk is full.", []])
})

test("the question about the space stays when somebody else answers the call", async () => {
  const toasts = toastsSaid()
  const { shows: shown } = await chat(spacesHub({ write: saves(RELEASE) }))
  await click(testId("ask-block"))
  await shown([])
  expect([shows("permission-card"), shows("space-allow")]).toEqual([false, true])
  await click(saveButton())
  expect([toasts(), shows("space-allow")]).toEqual([[["Release blocks computer:exec now.", true]], false])
})

test("a digit picks an option and never the button beside them", async () => {
  const { answers } = await chat(spacesHub(), prompt(undefined, [ALLOW, REJECT]))
  await press(testId("ask-block"), "3")
  expect([shows("space-allow"), answers]).toEqual([false, []])
  await press(testId("ask-block"), "2")
  expect(answers).toEqual([REJECTED])
})

test("the button tells two spaces of one name apart by their path", async () => {
  await chat(spacesHub({ view: TWO_RELEASES }))
  expect(testId("ask-block")?.textContent).toBe("Block in Caudra/Release")
})

test.each<[string, Partial<SpacesView>, Prompt, LinkedNode | null]>([
  ["while a hub manages this machine", { managed_by: "Home hub" }, prompt(), null],
  ["on a machine with spaces of its own", {}, prompt(), testMachine([], { spaces: { confirmed: null, blocked: "gpu has spaces of its own." } })],
  ["for a space this page does not know", {}, prompt({ space: "spc_gone", path: "Gone", tool: TOOL }), null],
  ["for a call that no limit names", {}, prompt(null), null],
  ["for a question that cannot be rejected once", {}, prompt(undefined, [ALLOW]), null],
])("there is no button %s", async (_, view, ask, machine) => {
  await chat(spacesHub({ view: { ...TEST_SPACES, ...view } }), ask, machine)
  expect([testIds("permission-card").length, shows("ask-block")]).toEqual([1, false])
})
