import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"

import { AttentionProvider } from "#web/attention/provider"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { NeedsYou, SHOW_ALL, SHOW_FEWER, WorkingEverywhere } from "#web/sessions/across-spaces"
import { SidebarScroller } from "#web/sessions/session-list"
import { buttonNamed, click, flush, mount, shows, testId, testIds, unmount } from "#web/test/spaces"
import type { AppSummary } from "@/apps/api"
import { APP, summary } from "@/apps/fixture"
import type { ReviewKind } from "@/attention/issues"
import type { SessionStall, SessionStatus } from "@/events/stream"
import type { ListedSession } from "@/sessions/api"
import { ATTENTION_LABELS } from "@/sessions/organization"
import type { SpaceId, SpacesView } from "@/spaces/api"
import type { AppState } from "@/store"
import { CLIENT, ONLY_GENERAL, RELEASE, spacesHub, testItem, testStatus, TWO_RELEASES } from "@/test/spaces"

const OTHER_APP = "digest"
const ASKS: SessionStatus["state"] = { blocked: "question" }
const STUCK: SessionStatus["state"] = { blocked: "provider" }
const SUBAGENT = { id: "tsk_review", name: "Review auth" }
const MIDDLE = 1
const PLAN = { items: [{ text: "read", status: "completed" as const }, { text: "write", status: "in_progress" as const }], first: 0, done: 1, cancelled: 0, total: 2 }
const NOTHING_HELD = { held: 0, commission: 0, commission_failed: 0, work_review: 0, budget: 0, approvals: [] }

type Doing = [id: string, state: SessionStatus["state"], space?: SpaceId | null, stall?: SessionStall]

const show = mock((_group?: string) => undefined)
const review = mock((_kind: ReviewKind) => undefined)
const open = mock<AppState["open"]>(() => undefined)
const revealInChat = mock<AppState["revealInChat"]>(() => undefined)

afterEach(() => {
  unmount()
  localStorage.clear()
  for (const spy of [show, review, open, revealInChat]) spy.mockClear()
})

const rowOf = (id: string, space?: SpaceId | null): ListedSession => ({ id, cwd: "/work/app", title: id, name: id, space })
const failing = (name: string): AppSummary => summary({ name, health: "failing" })
const many = (count: number, state: SessionStatus["state"]): Doing[] => Array.from({ length: count }, (_, index) => [`s${index}`, state, CLIENT])

/** What needs the user and what works, while the session of each of `doing` is in its space and does what its state says. */
async function list(doing: Doing[], state: Partial<AppState> = {}, view: SpacesView = TWO_RELEASES) {
  const { store, router } = await mount(spacesHub({ view }), (
    <SidebarProvider open>
      <AttentionProvider show={show} close={() => undefined} review={review}>
        <SidebarScroller>
          <NeedsYou />
          <WorkingEverywhere />
        </SidebarScroller>
      </AttentionProvider>
    </SidebarProvider>
  ))
  await act(async () => store.setState({
    connection: "online",
    listed: doing.map(([id, , space]) => rowOf(id, space)),
    known: Object.fromEntries(doing.map(([id, , space]) => [id, rowOf(id, space)])),
    statuses: Object.fromEntries(doing.map(([id, does, space, stall]) => [id, { ...testStatus(id, does, space), stall }])),
    open,
    revealInChat,
    ...state,
  }))
  await flush()
  return { router, store }
}

const sessionRow = (id: string) => testIds("session-row").find(({ dataset }) => dataset.sessionId === id)!
const rowsIn = (section: string) => testIds("session-row", testId(section)!).map(({ dataset }) => dataset.sessionId)
const endsIn = (section: string) => testIds("session-space", testId(section)!).map(({ textContent }) => textContent)
/** The rows of what needs the user besides sessions. */
const others = () => [...document.querySelectorAll<HTMLElement>('[data-testid^="needs-you-group-"]')]
const { input } = ATTENTION_LABELS

test.each<[string, SpacesView, string[], string[]]>([
  ["ends with its space, and with none while nobody decided it", TWO_RELEASES, [`General, ${input}`, `Caudra/Release, ${input}`, input], ["Client"]],
  ["names no space while there is only General", ONLY_GENERAL, [input, input, input], [""]],
])("every row %s", async (_, view, needs, working) => {
  await list([["old", ASKS], ["nested", ASKS, RELEASE], ["undecided", ASKS, null], ["works", "working", CLIENT]], {}, view)

  expect([endsIn("needs-you"), endsIn("working")]).toEqual([needs, working])
})

test.each<[string, number, AppSummary[], number, number, number, number, boolean]>([
  ["three sessions", 3, [], 0, 3, 0, 3, false],
  ["four sessions", 4, [], 0, 3, 0, 4, true],
  ["two sessions and two apps, which share a row,", 2, [failing(APP), failing(OTHER_APP)], 0, 2, 1, 4, false],
  ["two sessions, an app and five held messages", 2, [failing(APP)], 5, 2, 1, 8, true],
  ["three sessions and an app", 3, [failing(APP)], 0, 3, 0, 4, true],
])("%s take three rows at most, with the way to all of it once some is out of sight", async (_, sessions, appsListing, held, rows, groups, count, more) => {
  await list(many(sessions, ASKS), { appsListing, inboxSummary: { ...NOTHING_HELD, held } })

  expect([rowsIn("needs-you").length, others().length, testId("needs-you-count")!.textContent, shows("needs-you-open")]).toEqual([rows, groups, String(count), more])
})

test("folded, the section still counts what needs the user and leads to all of it", async () => {
  await list([["asks", ASKS]], { appsListing: [failing(APP)] })
  expect(shows("needs-you-open")).toBe(false)
  await click(testId("needs-you-toggle"))

  expect([rowsIn("needs-you"), others().length, testId("needs-you-count")!.textContent]).toEqual([[], 0, "2"])
  await click(testId("needs-you-open"))
  expect(show.mock.calls).toEqual([[undefined]])
})

test("three working sessions show until the user asks for the rest", async () => {
  await list(many(5, "working"))
  expect(rowsIn("working")).toEqual(["s0", "s1", "s2"])

  await click(buttonNamed(`${SHOW_ALL} 5`))
  expect(rowsIn("working")).toEqual(["s0", "s1", "s2", "s3", "s4"])

  await click(buttonNamed(SHOW_FEWER))
  expect(rowsIn("working")).toEqual(["s0", "s1", "s2"])
})

test.each<[string, SessionStatus["state"]]>([["needs-you", ASKS], ["working", "working"]])("the open session stays in sight in %s, past the first three and while folded", async (section, state) => {
  const { store } = await list(many(5, state))
  await act(async () => store.setState({ activeSessionId: "s4" }))
  expect(rowsIn(section)).toEqual(["s0", "s1", "s2", "s4"])

  await click(testId(`${section}-toggle`))
  expect(rowsIn(section)).toEqual(["s4"])
})

test("a session that works through a plan draws its steps below its name", async () => {
  await list([["plans", "working", CLIENT], ["works", "working", CLIENT]], { statuses: { plans: { ...testStatus("plans", "working", CLIENT), todos: PLAN }, works: testStatus("works", "working", CLIENT) } })
  const steps = (id: string) => testIds("plan-dot", sessionRow(id)).length

  expect([steps("plans"), steps("works"), endsIn("working")]).toEqual([PLAN.total, 0, ["Client", "Client"]])
})

const DOING: Doing[] = [
  ["stuck", STUCK, RELEASE, { provider: "Anthropic", cause: "spent", subagent: SUBAGENT, more: 0 }],
  ["stuck-itself", STUCK, RELEASE, { provider: "Anthropic", cause: "spent", more: 0 }],
  ["asks", ASKS, CLIENT],
  ["works", "working", CLIENT],
]

test.each<[string, string, unknown[][], unknown[][]]>([
  ["a session whose subagent waits for its provider opens that subagent", "stuck", [], [[rowOf("stuck", RELEASE), { kind: "subagent", id: SUBAGENT.id }]]],
  ["a session that waits for its provider itself opens its chat", "stuck-itself", [[rowOf("stuck-itself", RELEASE)]], []],
  ["a session that asks opens its chat", "asks", [[rowOf("asks", CLIENT)]], []],
  ["a session that works opens its chat", "works", [[rowOf("works", CLIENT)]], []],
])("a click on %s", async (_, id, opened, revealed) => {
  await list(DOING)
  await click(sessionRow(id))
  expect<unknown[]>([open.mock.calls, revealInChat.mock.calls]).toEqual([opened, revealed])
})

test.each(["shiftKey", "ctrlKey", "metaKey"])("a click with %s picks the row of a session with a stuck subagent, and opens nothing", async (key) => {
  await list(DOING)
  await act(async () => void sessionRow("stuck").dispatchEvent(new MouseEvent("click", { bubbles: true, [key]: true })))

  expect(sessionRow("stuck").dataset.selected).toBe("true")
  expect([open.mock.calls, revealInChat.mock.calls]).toEqual([[], []])
})

test("a middle click on a session with a stuck subagent opens its chat in a tab of its own", async () => {
  await list(DOING)
  await act(async () => void sessionRow("stuck").dispatchEvent(new MouseEvent("auxclick", { bubbles: true, button: MIDDLE })))
  expect([open.mock.calls, revealInChat.mock.calls]).toEqual([[[rowOf("stuck", RELEASE), "tab"]], []])
})

const APPS_AT = { revision: 1, items: [testItem("app", APP, APP, { home: RELEASE }), testItem("app", OTHER_APP, OTHER_APP)] }

test.each<[string, AppState["spaceItems"], string]>([
  ["its space", APPS_AT, "Caudra/Release"],
  ["General while no space lists it, as one that is new", { revision: 1, items: [] }, "General"],
  ["no space until it is read what the spaces hold", null, ""],
])("an app that fails names %s, and leads to its page", async (_, spaceItems, place) => {
  const { router } = await list([], { appsListing: [failing(APP)], spaceItems })
  expect(others().map(({ textContent }) => textContent)).toEqual([`${APP} needs attention${place}`])

  await click(others()[0]!)
  expect(router.latestLocation.pathname).toBe(`/hub/apps/${APP}`)
})

test("apps in several spaces name each of these and lead to the list of the apps", async () => {
  await list([], { appsListing: [failing(APP), failing(OTHER_APP)], spaceItems: APPS_AT })
  expect(others().map(({ textContent }) => textContent)).toEqual(["2 apps need attentionCaudra/Release, General"])

  await click(others()[0]!)
  expect(show.mock.calls).toEqual([["app:failure"]])
})

test("a held message, whose space the hub does not tell, leads to its review", async () => {
  await list([], { inboxSummary: { ...NOTHING_HELD, held: 1 } })
  expect(others().map(({ textContent }) => textContent)).toEqual(["1 message held"])

  await click(others()[0]!)
  expect(review.mock.calls).toEqual([["held"]])
})
