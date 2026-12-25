import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"

import { useTabFace } from "#web/center/tab-group"
import { AppSidebar } from "#web/components/app-sidebar"
import { ShellContext, type Shell } from "#web/components/shell"
import { SidebarProvider } from "#web/components/ui/sidebar"
import Home from "#web/home/home"
import { ELSEWHERE } from "#web/projects/scope"
import { activityLabel } from "#web/sessions/activity-mark"
import { noSessionsIn } from "#web/sessions/session-list"
import { click, cutAfter, flush, mount, testId, testIds, type, unmount } from "#web/test/spaces"
import { chatTab, HOME_TAB } from "@/center/model"
import type { SessionStatus } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import { PLACE_SEPARATOR, projectGroup, type Project } from "@/projects/api"
import { heldPath, searchPath, type ListedSession, type SessionMatch, type SessionPage } from "@/sessions/api"
import { GENERAL, type SpaceId } from "@/spaces/api"
import { PICKED_SPACE } from "@/spaces/text"
import { CANARY, CAUDRA, CLIENT, NEW_SPACE, RELEASE, spacesHub, TWO_RELEASES } from "@/test/spaces"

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
const status = ({ id, space }: ListedSession, state: SessionStatus["state"]): SessionStatus => ({ session: id, state, holder: "server", subagents: [], more: 0, space })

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
  const read: string[] = []
  const spaces = spacesHub()
  const known: Record<string, unknown> = { [heldPath()]: [], ...answers }
  const { store } = await mount({
    ...spaces,
    fetch: async (path, init) => {
      const answer = known[path.split("?")[0]!]
      if (answer === undefined) return spaces.fetch(path, init)
      read.push(path)
      return Response.json(answer)
    },
  }, (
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
    statuses: { [ASKS.id]: status(ASKS, { blocked: "question" }), [UNDECIDED.id]: status(UNDECIDED, "working") },
    workingOrder: [UNDECIDED.id],
  }))
  return { asked, read, store }
}

const spaceRow = (space: SpaceId) => testIds("switcher-space").find((element) => element.dataset.space === space)!
const pick = async (space: SpaceId) => {
  await click(testId("scope-switcher"))
  await click(spaceRow(space))
}
const rows = (id: string, within?: ParentNode) => testIds(id, within).map((element) => element.dataset.sessionId ?? "")

test("the switcher lists each space in the one around it", async () => {
  await open()
  await click(testId("scope-switcher"))

  const around = (element: HTMLElement) => element.closest("li")!.parentElement!.closest("li")?.querySelector<HTMLElement>('[data-testid="switcher-space"]')?.dataset.space
  expect(testIds("switcher-space").map((element) => [element.dataset.space, element.textContent, around(element)])).toEqual([
    [GENERAL, "General", undefined],
    [CAUDRA, "Caudra", undefined],
    [RELEASE, "Release", CAUDRA],
    [CANARY, "Canary", RELEASE],
    [CLIENT, "ClientInput", undefined],
  ])
})

test("the switcher lists the spaces, and so counts their sessions, only while it is open", async () => {
  await open()
  const listed = () => testIds("switcher-space").length > 0

  expect(listed()).toBe(false)
  await click(testId("scope-switcher"))
  expect(listed()).toBe(true)
  await click(testId("scope-switcher"))
  expect(listed()).toBe(false)
})

test("the switcher and its button tell two spaces of one name apart", async () => {
  const { store } = await open()
  await act(async () => store.setState({ spaces: TWO_RELEASES }))
  await pick(NEW_SPACE)
  expect(testId("scope-label")?.textContent).toBe("Client/Release")

  await click(testId("scope-switcher"))
  expect([RELEASE, NEW_SPACE].map((space) => spaceRow(space).textContent)).toEqual(["Caudra/Release", "Client/Release"])
})

test("a picked space names itself in the switcher and asks for its sessions, until a project or every project is picked", async () => {
  const { asked, store } = await open()

  await pick(CAUDRA)
  expect([testId("scope-label")?.textContent, testId("scope-switcher")?.getAttribute("aria-expanded")]).toEqual(["Caudra", "false"])
  expect(asked).toEqual([CAUDRA])

  await click(testId("scope-switcher"))
  expect(testIds("switcher-space").filter((element) => element.getAttribute("aria-current") === "true").map((element) => element.dataset.space)).toEqual([CAUDRA])
  await click(testId("project"))
  expect([store.getState().space, store.getState().group]).toEqual([null, projectGroup(APP)])
  expect(testId("scope-label")?.textContent).toBe(APP.name)

  await pick(CLIENT)
  await act(async () => store.getState().pickProject(null))
  await flush()
  expect(testId("scope-label")).toBeNull()
})

test("the switcher and Home say that a space is picked while its name is not known", async () => {
  const { store } = await open()
  await pick(CAUDRA)
  await act(async () => store.setState({ spaces: null }))

  expect(["scope-label", "home-heading"].map((id) => testId(id)?.textContent)).toEqual([PICKED_SPACE, PICKED_SPACE])
})

test("a picked space lists its own sessions and projects, and what waits or works in every space with its name", async () => {
  await open()
  await pick(CAUDRA)

  expect(rows("session-row")).toEqual([ASKS.id, UNDECIDED.id, RELEASED.id])
  expect(testIds("session-place").map(({ textContent }) => textContent)).toEqual(["Client · Site", "Site", "Release · App"])
  expect(["home-needs", "home-working", "home-resume"].map((section) => rows("home-session", testId(section)!))).toEqual([[ASKS.id], [UNDECIDED.id], [RELEASED.id]])
  expect(testIds("home-place").map(({ dataset }) => dataset.root)).toEqual([APP.root, TOOLS.root])
})

test("the button of a picked space tells what waits in other spaces, and Home leaves their files out", async () => {
  const { store } = await open([])
  await act(async () => store.setState(({ statuses }) => ({
    statuses: { ...statuses, [RELEASED.id]: status(RELEASED, { blocked: "question" }) },
    recentFiles: [APP, SITE].map(({ id }) => ({ node: SELF_NODE, worktree: id, path: "notes.md", at: 0 })),
  })))
  await pick(CAUDRA)

  expect(testId("scope-switcher")!.title).toEndWith(`${ELSEWHERE}${activityLabel({ pill: "input", count: 1, subagents: 0, shells: 0 })}`)
  expect(testId("home-summary", testId("home-files")!)!.textContent).toBe("1 file")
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
  ["every space while none is picked, and names all but General", null, [RELEASED, IN_GENERAL, UNDECIDED], ["Release · App", undefined, undefined]],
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
