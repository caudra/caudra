import { afterEach, expect, test } from "bun:test"
import { act } from "react"

import { App, LimitQuestionHost } from "#web/App"
import { ChatPane } from "#web/chat/chat-pane"
import { MESSAGE_LIST, selectionMarkdown } from "#web/chat/selection-markdown"
import { NoticeRow } from "#web/chat/timeline-row"
import RefusalCard from "#web/spaces/refusal-card"
import { buttonNamed, changeElsewhere, click, flush, mount, pause, saveButton, shows, SpacePage, testId, testIds, toastsSaid, unmount } from "#web/test/spaces"
import type { DeferredOutput, ToolOutput } from "@/acp/structured"
import { ERROR_HEADING, sectionsMarkdown, USER_HEADING } from "@/chat/copy-markdown"
import { emptySession, reduce } from "@/chat/reducer"
import { ServicesContext, type ChatServices } from "@/chat/transcript"
import type { ChatEvent, Decision } from "@/chat/types"
import { SELF_NODE } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { SPACES_PATH, type SpacesView } from "@/spaces/api"
import { spaceOf, type SpaceRefusal } from "@/spaces/model"
import type { LimitPart, Refusal } from "@/spaces/refusal"
import { allowWords, andMore, CANCEL, ONLY_IN_PROJECTS_HERE, ONLY_READS_HERE, removesEntry } from "@/spaces/text"
import { CAUDRA, CLIENT, OUT_OF_REACH, RELEASE, saves, spacesHub, TEST_SPACES, testMachine, TWO_RELEASES, withSpace, written, type SpacesHub } from "@/test/spaces"

const SESSION = "s1"
const REASON = "The limits refused this."
const BY = { space: { id: RELEASE, name: "Launch" } }
const blocks = (item: string, part: LimitPart = "tool"): SpaceRefusal => ({ refusal: "blocked", part, item, by: BY })
const SHELL = blocks("shell")
const LOOK: SpaceRefusal = { refusal: "blocked", part: "tool", item: "shell", by: BY, reads: true }
const PUSH: SpaceRefusal = { refusal: "blocked_call", call: { tool: "shell", scope: "git push *" }, by: BY }
const PAUSED: SpaceRefusal = { refusal: "paused", by: BY }
const GPU = testMachine([], { spaces: { confirmed: 12, blocked: null } })

afterEach(unmount)

const prompt: ChatEvent = { type: "update", update: { sessionUpdate: "user_message_chunk", messageId: "m1", content: { type: "text", text: "Ship it" } } }
const begun: ChatEvent = { type: "turn-started", promptId: "p1" }
const ended: ChatEvent = { type: "turn-ended", promptId: "p1", stopReason: "end_turn", error: null }
const refusedTurn = (refusal: Refusal): ChatEvent[] => [begun, { type: "turn-ended", promptId: "p1", stopReason: null, error: REASON, limitRefused: refusal }]
const call = (toolCallId: string, toolName: string, status: "completed" | "failed", output?: ToolOutput | DeferredOutput): ChatEvent => ({
  type: "update", update: { sessionUpdate: "tool_call", toolCallId, title: toolCallId, status, _meta: { caudra: { toolName, card: { collapsed: true, compact: false, write: false, row: true, live: null, label: toolName }, output } } },
})
const refusedCall = (refusal: Refusal, id = "c1") => call(id, "shell", "failed", { Plain: { text: REASON, state: { refusal } } })
const snippet = (...refusals: Refusal[]): ToolOutput => ({
  Code: { code: "", outcome: { status: "completed" }, calls: refusals.map((refusal) => ({ server: "host", tool: "run", input: {}, status: "refused", error: REASON, refusal })) },
})

/** A chat on `machine`, or on that of the server, where `events` happened. */
async function chat(hub: SpacesHub, events: ChatEvent[], machine: LinkedNode | null = null) {
  const page = await mount(hub, <><ChatPane sessionId={SESSION} /><LimitQuestionHost /></>, { nodes: machine ? [machine] : [] })
  const session = reduce({ ...emptySession(SESSION, "/proj"), readiness: "ready", node: machine?.id ?? SELF_NODE }, [prompt, ...events])
  await act(async () => page.store.setState({ chatConnection: "open", sessions: { [SESSION]: session } }))
  await flush()
  return page
}

/** A hub where Release stops blocking what a card asks for. */
function releaseHub(removed: string[] = []): SpacesHub {
  const hub: SpacesHub = spacesHub({
    write: (sent) => {
      if (!sent.preview) hub.view = withSpace(hub.view, RELEASE, { limits: {} })
      return { ...saves(RELEASE)(sent), removed }
    },
  })
  return hub
}

const cards = () => testIds("refusal-card").map((card) => [...card.querySelectorAll("p")].map(({ textContent }) => textContent))
const said = () => testIds("refusal-allowed").map(({ textContent }) => textContent)
const allow = async () => {
  await click(testId("refusal-allow"))
  await click(saveButton())
}

test.each<[SpaceRefusal, string, string, string | null]>([
  [SHELL, "shell", "Allow in Release", null],
  [PUSH, "shell git push *", "Allow in Release", null],
  [blocks("github", "connection"), "the connection github", "Allow in Release", null],
  [{ refusal: "not_read_only", by: BY }, ONLY_READS_HERE, "Open Release", "?edit=commands"],
  [{ refusal: "outside_projects", by: BY }, ONLY_IN_PROJECTS_HERE, "Open Release", "?edit=changes_only_in_projects"],
  [{ refusal: "unnamed", part: "repository", by: BY }, REASON, "Open Release", "?edit=repositories"],
  [{ refusal: "spent", budget: { usd: 5, per: "day" }, next: "2026-12-26", by: BY }, REASON, "Open Release", "?edit=budget"],
  [{ refusal: "unpriced", model: "local/qwen", by: BY }, REASON, "Open Release", "?edit=budget"],
  [PAUSED, REASON, "Open Release", ""],
])("the card of a call that a space refused with %j says %p, by the name the space has now, and offers %p", async (refusal, told, action, search) => {
  await chat(spacesHub(), [refusedCall(refusal)])

  const offered = testId("refusal-card")!.querySelector("button, a")!
  expect([cards(), offered.textContent, offered.getAttribute("title"), offered.getAttribute("href")]).toEqual([[["Blocked by Release", told]], action, action, search === null ? null : `/spaces/${RELEASE}/limits${search}`])
  expect(document.getElementById(offered.getAttribute("aria-describedby")!)?.textContent).toBe(`Blocked by Release${told}`)
  expect(testId("refusal-card")!.closest('[data-testid="tool-card"]') === null).toBe(true)
})

test.each([
  [0, "Allow read-only commands in Release", { read_only_commands: true }, "Release allows read-only commands now."],
  [1, "Allow in Release", { part: "tool", item: "shell" }, "Release allows shell now."],
])("the card of a refused command that only reads has two buttons, and number %p says %p and allows %j", async (at, name, body, told) => {
  const hub = releaseHub()
  await chat(hub, [refusedCall(LOOK)])
  const buttons = testIds("refusal-allow")
  expect([buttons.length, buttons[at]!.textContent, buttons[at]!.title]).toEqual([2, name, name])
  await click(buttons[at]!)
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ path: `${SPACES_PATH}/${RELEASE}/allow`, preview: false, body })
  expect([said(), shows("refusal-allow")]).toEqual([[told], false])
})

test("a file change that an outer space refused opens its limit, not the inner space's", async () => {
  const view = withSpace(TEST_SPACES, CAUDRA, { limits: { changes_only_in_projects: true } })
  const refusal: SpaceRefusal = { refusal: "outside_projects", by: { space: { id: CAUDRA, name: "Caudra" } } }
  await mount(spacesHub({ view }), <ServicesContext value={{ node: SELF_NODE }}><RefusalCard refusal={refusal} /><SpacePage /></ServicesContext>, { at: `/spaces/${RELEASE}/limits` })
  expect(testId("refusal-open")?.textContent).toBe("Open Caudra")
  await click(testId("refusal-open"))
  expect(testId("limits-page")?.dataset.space).toBe(CAUDRA)
  expect(document.activeElement?.getAttribute("data-testid")).toBe("files-projects")
})

test("the card and the toast tell two spaces of one name apart by their path", async () => {
  const toasts = toastsSaid()
  const hub = releaseHub()
  hub.view = TWO_RELEASES
  await chat(hub, [refusedCall(SHELL), refusedCall(PAUSED, "c2")])
  expect([cards(), testId("refusal-allow")?.textContent, testId("refusal-open")?.textContent]).toEqual([
    [["Blocked by Caudra/Release", "shell"], ["Blocked by Caudra/Release", REASON]], "Allow in Caudra/Release", "Open Caudra/Release",
  ])
  await allow()
  expect([said(), toasts()]).toEqual([["Caudra/Release allows shell now."], [["Caudra/Release allows shell now.", true]]])
})

test.each<[Refusal]>([
  [{ ...SHELL, by: { task: "scout" } }],
  [{ ...SHELL, by: { agent: "reviewer" } }],
  [{ refusal: "outside_projects", by: { task: "scout" } }],
  [{ refusal: "outside_projects", by: { agent: "reviewer" } }],
  [{ refusal: "gone" }],
  [{ refusal: "unreadable", error: "database is locked" }],
])("no card shows for %j, and the turn that ended with it keeps its notice", async (refusal) => {
  await chat(spacesHub(), [refusedCall(refusal), ...refusedTurn(refusal)])
  expect([cards(), testId("notice")?.textContent]).toEqual([[], REASON])
})

test.each<[string, Partial<SpacesView>, LinkedNode | null]>([
  ["a space that is gone", { spaces: TEST_SPACES.spaces.filter(({ id }) => id !== RELEASE) }, null],
  ["a machine with spaces of its own", {}, testMachine([], { spaces: { confirmed: null, blocked: "gpu has spaces of its own." } })],
  ["a machine that is offline", {}, { ...GPU, online: false }],
])("what %s blocked is told without a button", async (_, view, machine) => {
  await chat(spacesHub({ view: { ...TEST_SPACES, ...view } }), [refusedCall(SHELL), refusedCall(PAUSED, "c2")], machine)
  expect([cards(), document.querySelectorAll('[data-testid="refusal-card"] :is(button, a)').length]).toEqual([[["Blocked by Launch", "shell"], ["Blocked by Launch", REASON]], 0])
})

test("while a hub manages this machine, the limits can be opened and nothing can be allowed", async () => {
  await chat(spacesHub({ view: { ...TEST_SPACES, managed_by: "Home hub" } }), [refusedCall(SHELL), refusedCall(PAUSED, "c2")])
  expect([cards(), testIds("refusal-allow").length, testIds("refusal-open").length]).toEqual([[["Blocked by Release", "shell"], ["Blocked by Release", REASON]], 0, 1])
})

test.each<[string, ChatServices, boolean]>([
  ["a subagent of an open chat", { sessionId: `${SESSION}/scout`, rootSessionId: SESSION }, true],
  ["a question beside an open chat", { rootSessionId: SESSION, sideThread: true }, true],
  ["a session that this page only watches", { sessionId: "s2", childConversation: true }, false],
  ["an incognito chat on a machine that is not linked", { node: GPU.id, sideThread: true }, false],
])("whether the card of %s has a button", async (_, services, offered) => {
  const { store } = await mount(spacesHub(), <ServicesContext value={services}><RefusalCard refusal={SHELL} text={REASON} /></ServicesContext>)
  await act(async () => store.setState({ sessions: { [SESSION]: emptySession(SESSION, "/proj") } }))
  expect([shows("refusal-card"), shows("refusal-allow")]).toEqual([true, offered])
})

test("a snippet shows one card for each distinct refusal of its calls", async () => {
  await chat(spacesHub(), [call("c1", "code", "completed", snippet(SHELL, SHELL, PUSH, { ...SHELL, by: { task: "scout" } }))])
  expect(testIds("refusal-allow")).toHaveLength(2)
})

test.each([[3, null], [20, andMore(17)]])("a snippet with %p distinct refusals shows the cards of the first three, and then %p", async (count, rest) => {
  const refusals = Array.from({ length: count }, (_, index) => blocks(`browser:${index}`))
  await chat(spacesHub(), [call("c1", "code", "completed", snippet(...refusals))])
  expect([cards().map(([, told]) => told), testId("refusals-more")?.textContent ?? null]).toEqual([["browser:0", "browser:1", "browser:2"], rest])
})

test("a call whose output is not loaded names what was blocked", async () => {
  await chat(spacesHub(), [call("c1", "code", "completed", { deferred: true, bytes: 1, handle: "h", refusals: [{ path: [1], refusal: SHELL }, { path: [2, 0], refusal: PUSH }] })])
  expect(cards()).toEqual([["Blocked by Release", "shell"], ["Blocked by Release", "shell git push *"]])
})

test("the card stays in sight when the work around its call folds", async () => {
  await chat(spacesHub(), [begun, call("c1", "file_read", "completed"), refusedCall(SHELL, "c2"), call("c3", "file_read", "completed"), ended])
  expect([testId("work-group")?.dataset.open, cards()]).toEqual(["false", [["Blocked by Release", "shell"]]])
})

test.each<[string, LinkedNode | null]>([
  ["this machine", null],
  ["a machine that follows the spaces of this server", GPU],
])("a chat on %s allows what was blocked in the space of this server, after a look at what that removes", async (_, machine) => {
  const toasts = toastsSaid()
  const hub = releaseHub(["browser:*"])
  const open = blocks("browser:open")
  await chat(hub, [refusedCall(open), refusedCall(open, "c2"), refusedCall(SHELL, "c3")], machine)
  act(() => testId("refusal-allow")!.focus())
  await click(testId("refusal-allow"))
  expect([testId("space-allow")!.querySelector("h2")!.textContent, testId("space-review")!.textContent]).toEqual(["Allow browser:open in Caudra/Release?", removesEntry("browser:*")])

  await click(saveButton())
  const request = { method: "POST", path: `${SPACES_PATH}/${RELEASE}/allow`, revision: '"12"', body: { part: "tool", item: "browser:open" } }
  expect(hub.sent).toEqual([{ ...request, preview: true }, { ...request, preview: false }])
  expect(toasts()).toEqual([["Release allows browser:open now.", true]])
  expect([said(), testIds("refusal-allow").length]).toEqual([["Release allows browser:open now.", "Release allows browser:open now."], 1])
  const card = testId("refusal-card")!
  // Happy DOM focuses any element, a browser only one with a tabindex.
  expect([shows("space-allow"), document.activeElement === card, card.getAttribute("tabindex")]).toEqual([false, true, "-1"])
})

test("a no allows nothing, and the card goes on offering it", async () => {
  await chat(releaseHub(), [refusedCall(SHELL)])
  await click(testId("refusal-allow"))
  await click(buttonNamed(CANCEL))
  expect([shows("space-allow"), said(), shows("refusal-allow")]).toEqual([false, [], true])
})

test("the card warns until what it shows is allowed", async () => {
  await chat(releaseHub(), [refusedCall(SHELL)])
  const warns = () => testId("refusal-card")!.querySelector(".lucide-circle-alert") !== null
  const before = warns()
  await allow()
  expect([before, warns()]).toEqual([true, false])
})

test("a turn that a space refused shows its reason once, and once that is allowed says to send the message again", async () => {
  const hub = releaseHub()
  await chat(hub, refusedTurn(SHELL))
  expect([cards(), shows("notice")]).toEqual([[["Blocked by Release", REASON]], false])
  await allow()
  expect(said()).toEqual(["Release allows shell now. Send your message again."])
})

test("the decisions about a turn that a space refused stand under its card", async () => {
  const checked: Decision = { subject: "root", feature: "shell", label: "shell_effect", chip: "no matches", state: "quiet", details: [] }
  await mount(spacesHub(), <NoticeRow item={{ type: "notice", key: "n1", text: REASON, ended: "error", limitRefused: SHELL, decisions: [checked] }} />)
  expect([shows("refusal-card"), document.querySelectorAll(".decision-chips").length]).toEqual([true, 1])
})

test("a turn that a space refused is copied as an error, without what its card offers", async () => {
  await chat(spacesHub(), refusedTurn(PAUSED))
  const list = document.querySelector(`[${MESSAGE_LIST}]`)!
  const everything = document.createRange()
  everything.selectNodeContents(list)
  expect(selectionMarkdown(everything, list)).toBe(sectionsMarkdown([
    { heading: USER_HEADING, body: "Ship it" },
    { heading: ERROR_HEADING, body: `Blocked by Release\n${REASON}`, fenced: true },
  ]))
})

test("what the space allows already says so", async () => {
  await chat(spacesHub({ write: () => written() }), [refusedCall(SHELL)])
  await allow()
  expect(said()).toEqual(["Release allows this already."])
})

test("the button comes back when the space changes again, and not when another does", async () => {
  const hub = releaseHub()
  const { store } = await chat(hub, [refusedCall(SHELL)])
  await allow()
  await changeElsewhere(hub, store, withSpace(hub.view, CLIENT, { paused: true }))
  expect([said(), shows("refusal-allow")]).toEqual([["Release allows shell now."], false])
  await changeElsewhere(hub, store, withSpace(hub.view, RELEASE, { limits: { tools: { except: ["shell"] } } }))
  expect([said(), shows("refusal-allow")]).toEqual([[], true])
})

test.each(OUT_OF_REACH)("the question about a space that %s stays open and says why, and the focus goes to the card once it closes", async (_, view, write, why) => {
  const hub = releaseHub()
  const { store } = await chat(hub, [refusedCall(SHELL)])
  act(() => testId("refusal-allow")!.focus())
  await click(testId("refusal-allow"))
  hub.write = write
  await changeElsewhere(hub, store, view)
  await pause()
  expect([testId("space-edit-failed")?.textContent, shows("space-changed"), saveButton().disabled, shows("refusal-allow")]).toEqual([why, false, true, false])
  await click(buttonNamed(CANCEL))
  await pause()
  expect([shows("space-allow"), document.activeElement === testId("refusal-card")]).toEqual([false, true])
})

test("the app asks what a card in a chat wants to allow, but not while the browser is signed out", async () => {
  const { store } = await mount(spacesHub(), <App />)
  const allowance = { part: "tool", item: "shell" } as const
  act(() => store.getState().askAboutLimit({ edit: { kind: "allow", id: RELEASE, allowance }, words: allowWords(TEST_SPACES, spaceOf(TEST_SPACES, RELEASE)!, allowance) }))
  const shown = []
  for (const connection of ["connecting", "signed-out", "connecting"] as const) {
    await act(async () => store.setState({ connection }))
    await flush()
    shown.push(shows("space-allow"))
  }
  expect(shown).toEqual([true, false, true])
})

test("the question stays open when its card leaves the page, and the card says what was allowed once it is back", async () => {
  const toasts = toastsSaid()
  const hub = releaseHub()
  const { store } = await chat(hub, [refusedCall(SHELL)])
  const { sessions } = store.getState()
  await click(testId("refusal-allow"))
  await act(async () => store.setState({ sessions: {} }))
  expect([shows("refusal-card"), shows("space-allow")]).toEqual([false, true])
  await click(saveButton())
  expect(toasts()).toEqual([["Release allows shell now.", true]])
  await act(async () => store.setState({ sessions }))
  await flush()
  expect([said(), shows("space-allow")]).toEqual([["Release allows shell now."], false])
})
