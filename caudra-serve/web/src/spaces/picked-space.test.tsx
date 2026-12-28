import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"

import { useTabFace } from "#web/center/tab-group"
import { AppSidebar } from "#web/components/app-sidebar"
import { ShellContext, type Shell } from "#web/components/shell"
import { SidebarProvider } from "#web/components/ui/sidebar"
import Home from "#web/home/home"
import { ALL_PROJECTS } from "#web/projects/project-tree"
import { noSessionsIn } from "#web/sessions/session-list"
import { click, cutAfter, flush, mount, testId, testIds, type, unmount } from "#web/test/spaces"
import { chatTab, HOME_TAB } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import { PLACE_SEPARATOR, projectGroup, type Project } from "@/projects/api"
import { heldPath, searchPath, type ListedSession, type SessionMatch, type SessionPage } from "@/sessions/api"
import { ATTENTION_LABELS } from "@/sessions/organization"
import type { SpaceId } from "@/spaces/api"
import { PICKED_SPACE } from "@/spaces/text"
import { CAUDRA, CLIENT, RELEASE, spacesHub, testStatus } from "@/test/spaces"

const APP: Project = { id: "app", root: "/work/app", name: "App", worktrees: null, sessions: [], spaces: [CAUDRA] }
const TOOLS: Project = { id: "tools", root: "/work/tools", name: "Tools", worktrees: null, sessions: [], spaces: [RELEASE] }
const SITE: Project = { id: "site", root: "/work/site", name: "Site", worktrees: null, sessions: [], spaces: [CLIENT] }

const row = (id: string, { root }: Project, space: SpaceId | null): ListedSession => ({ id, cwd: root, title: id, name: id, space })
const RELEASED = row("released", APP, RELEASE)
const ASKS = row("asks", SITE, CLIENT)
const UNDECIDED = row("undecided", SITE, null)
const RESTS = row("rests", SITE, CLIENT)
const IN_GENERAL = { ...row("in-general", SITE, null), space: undefined }
const hit = ({ id, cwd, space }: ListedSession): SessionMatch => ({ id, cwd, title: id, time: "", snippet: [], space })

afterEach(() => {
  unmount()
  mock.restore()
  localStorage.clear()
})

const ChatTab = () => <output data-testid="chat-tab-name">{useTabFace(chatTab(RESTS.id, SELF_NODE)).label}</output>

/** The sidebar, Home and the tab of the chat {@link RESTS} of a hub whose spaces hold {@link APP}, {@link TOOLS} and {@link SITE}, each
 * space listing `sessions`. Its other `answers` go by the path before the question mark. */
async function open(sessions: ListedSession[] = [RELEASED], answers: Record<string, unknown> = {}) {
  spyOn(globalThis, "fetch").mockImplementation((() => new Promise(() => undefined)) as unknown as typeof globalThis.fetch)
  const asked: unknown[] = []
  const hub = spacesHub({ answers: { [heldPath()]: [], ...answers } })
  const { store } = await mount(hub, (
    <SidebarProvider open>
      <ShellContext.Provider value={{} as Shell}>
        <AppSidebar collapsible="none" />
        <Home id={HOME_TAB} shown />
        <ChatTab />
      </ShellContext.Provider>
    </SidebarProvider>
  ))
  const list = async (_cursor?: string, _archived?: boolean, _on?: unknown, space?: SpaceId): Promise<SessionPage> => {
    asked.push(space)
    return { sessions, nextCursor: null }
  }
  await act(async () => store.setState({
    connection: "online", chatConnection: "open", projectTree: [APP, TOOLS, SITE], refreshProjects: async () => undefined, listSessions: list,
    known: Object.fromEntries([RELEASED, ASKS, UNDECIDED, RESTS].map((session) => [session.id, session])),
    statuses: { [ASKS.id]: testStatus(ASKS.id, { blocked: "question" }, ASKS.space), [UNDECIDED.id]: testStatus(UNDECIDED.id, "working", UNDECIDED.space) },
    workingOrder: [UNDECIDED.id],
  }))
  return { asked, read: hub.read, store }
}

const pick = async (space: SpaceId) => {
  await click(testId("space-switcher"))
  await click(testIds("space-choice").find(({ dataset }) => dataset.space === space)!)
}
const rows = (id: string, within?: ParentNode) => testIds(id, within).map(({ dataset }) => dataset.sessionId)
const ends = (section: string) => testIds("session-space", testId(section)!).map(({ textContent }) => textContent)

test("a picked space and a project of it name themselves above the sessions they ask for", async () => {
  const { asked, store } = await open()
  await pick(CAUDRA)
  expect(["space-switcher", "scope-switcher"].map((id) => testId(id)?.textContent)).toEqual(["Caudra", ALL_PROJECTS])
  expect(asked).toEqual([CAUDRA])

  await click(testId("scope-switcher"))
  await click(testId("project"))
  expect(["space-switcher", "scope-switcher"].map((id) => testId(id)?.textContent)).toEqual(["Caudra", APP.name])
  expect([store.getState().space, store.getState().group]).toEqual([CAUDRA, projectGroup(APP)])
})

test("a picked space lists its own sessions and projects, and what waits or works in every space with its name", async () => {
  await open()
  await pick(CAUDRA)

  expect(["needs-you", "working", "sessions"].map((section) => rows("session-row", testId(section)!))).toEqual([[ASKS.id], [UNDECIDED.id], [RELEASED.id]])
  expect([ends("needs-you"), ends("working"), testId("session-place", testId("sessions")!)?.textContent]).toEqual([[`Client, ${ATTENTION_LABELS.input}`], [""], "Release · App"])
  expect(["home-needs", "home-working", "home-resume"].map((section) => rows("home-session", testId(section)!))).toEqual([[ASKS.id], [UNDECIDED.id], [RELEASED.id]])
  expect(testIds("home-place").map(({ dataset }) => dataset.root)).toEqual([APP.root, TOOLS.root])
})

test("Home leaves out the files of other spaces, and says that a space is picked while its name is not known", async () => {
  const { store } = await open([])
  await act(async () => store.setState({ recentFiles: [APP, SITE].map(({ id }) => ({ node: SELF_NODE, worktree: id, path: "notes.md", at: 0 })) }))
  await pick(CAUDRA)
  expect([testId("home-heading")?.textContent, testId("home-summary", testId("home-files")!)?.textContent]).toEqual(["Caudra", "1 file"])

  await act(async () => store.setState({ spaces: null }))
  expect(testId("home-heading")?.textContent).toBe(PICKED_SPACE)
})

test("the rows of a picked project name a space only where it is not the project's own, whether the session is open or rests", async () => {
  const { store } = await open([], { [projectGroup(SITE).sessions]: { sessions: [ASKS, RESTS, IN_GENERAL, row("shared", SITE, RELEASE)], nextCursor: null } })
  await act(async () => store.getState().pickProject(projectGroup(SITE)))
  await flush()

  expect(testIds("session-row").map((element) => [element.dataset.sessionId, testId("session-place", element)?.textContent])).toEqual([
    [ASKS.id, undefined], [UNDECIDED.id, undefined], [RESTS.id, undefined], [IN_GENERAL.id, "General · Site"], ["shared", "Release · Site"],
  ])
  expect(testIds("home-session").filter(({ textContent }) => textContent!.includes(PLACE_SEPARATOR)).map(({ dataset }) => dataset.sessionId)).toEqual([IN_GENERAL.id, "shared"])
})

test.each<[string, SpaceId | null, ListedSession[], (string | undefined)[]]>([
  ["the picked space, and names a space inside it", CAUDRA, [row("own", APP, CAUDRA), RELEASED], [undefined, "Release · App"]],
  ["every space while none is picked, and names each", null, [RELEASED, IN_GENERAL, UNDECIDED], ["Release · App", "General · Site", undefined]],
])("a search looks in %s", async (_, space, found, places) => {
  const { read } = await open([], { [searchPath()]: { matches: found.map(hit), indexing: false } })
  if (space) await pick(space)
  await type(testId("session-search"), "build")
  await act(async () => document.querySelector<HTMLFormElement>('[role="search"]')!.requestSubmit())
  await flush()

  expect(read.filter((path) => path.startsWith(searchPath()))).toEqual([`${searchPath()}?${new URLSearchParams({ q: "build", ...(space && { space }) })}`])
  expect(testIds("match").map((element) => testId("match-place", element)?.textContent)).toEqual(places)
  expect(testIds("match").flatMap((element) => cutAfter("Release", element))).toEqual(["App"])
})

test("the tab of a chat keeps its name while the picked space does not list it", async () => {
  await open()
  await pick(CAUDRA)

  expect(testId("chat-tab-name")?.textContent).toBe(RESTS.name)
})

test("an empty space says that it has no sessions, below what waits or works elsewhere", async () => {
  await open([])
  await pick(CAUDRA)

  expect(rows("session-row")).toEqual([ASKS.id, UNDECIDED.id])
  expect(document.body.textContent).toContain(noSessionsIn("Caudra"))
})
