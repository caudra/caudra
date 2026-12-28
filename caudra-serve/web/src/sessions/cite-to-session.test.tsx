import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CiteSelection } from "#web/chat/cite"
import { citedRange } from "#web/chat/cite-source"
import { CITE_LABEL, QUOTE_ELSEWHERE } from "@/chat/cite-words"
import { emptySession } from "@/chat/reducer"
import { ChatRowMenu } from "#web/chat/row-menu"
import { fixedTranscript, ServicesContext, TranscriptContext } from "@/chat/transcript"
import type { MessageItem } from "@/chat/types"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { Project, ProjectSession } from "@/projects/api"
import type { Source } from "@/sessions/source"
import { createAppStore, StoreContext, type AppState, type AppStore } from "@/store"
import { appRouter } from "#web/router"
import { CiteToSession } from "./cite-to-session"
import { SEARCH_SESSIONS } from "@/sessions/send-to"
import { addToLabel, CHOOSE_SESSION, SessionPickerHost } from "./send-to-session"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const ROOT = "/work/app"
const PATH = "src/main.rs"
const QUOTE = "a line worth adding"
const OPEN: ProjectSession = { id: "open", title: "Fix the login form", cwd: ROOT, updated_at: 3 }
const OTHER: ProjectSession = { id: "other", title: "Try the redesign", cwd: ROOT, updated_at: 2 }
const APP: Project = { id: "app", root: ROOT, name: "app", worktrees: null, sessions: [OPEN, OTHER] }
const FILE: Source = { kind: "file", node: SELF_NODE, root: ROOT, path: PATH }

const mounted: Root[] = []
// Radix restores focus in a task after unmount.
const settleFocus = () => act(() => new Promise<void>((resolve) => setTimeout(resolve)))
afterEach(async () => {
  mock.restore()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  await settleFocus()
  document.getSelection()?.removeAllRanges()
  document.body.replaceChildren()
})

async function mount(page: ReactNode, projects: Project[] = [APP]) {
  const store: AppStore = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const open = mock((_session: { id: string }, _placement?: unknown) => undefined)
  const newSession = mock(async (_cwd: string, _model?: string, _node?: NodeId): Promise<string | null> => null)
  store.setState({ projectTree: projects, open, focusCenterTab: () => undefined, newSession } as Partial<AppState>)
  const router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${OPEN.id}`] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          {page}
          <SessionPickerHost />
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  const quoted = (id: string) => (store.getState().drafts[id]?.attachments ?? []).flatMap((attachment) => (attachment.kind === "context" ? [attachment.text] : []))
  return { quoted, opened: () => open.mock.calls.map(([session]) => session.id) }
}

/** Selects the text of the element whose `data-cite` names `label`, as the page shows an offer for it. */
async function select(label: string) {
  await act(async () => {
    document.getSelection()!.selectAllChildren(document.querySelector(`[data-cite="${label}"]`)!)
    document.dispatchEvent(new Event("selectionchange"))
    await new Promise<void>((done) => requestAnimationFrame(() => done()))
  })
}

const button = (name: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].find((node) => node.textContent === name || node.getAttribute("aria-label") === name) ?? null
const rows = () => [...document.querySelectorAll<HTMLElement>('[role="option"][data-session-id]')].map((row) => row.dataset.sessionId)
const editor = (
  <CiteToSession source={FILE}>
    <p data-cite={PATH}>{QUOTE}</p>
  </CiteToSession>
)

test.each([
  ["the offer's button", () => button(addToLabel(OPEN))!.click()],
  ["the cite shortcut", () => {
    const cited = citedRange()!
    cited.destination!(cited.context)
  }],
])("a file's selection goes by %s to the session the file adds to, whose chat shows", async (_, add) => {
  const { quoted, opened } = await mount(editor)
  await select(PATH)

  await act(async () => add())

  expect(quoted(OPEN.id)).toEqual([QUOTE])
  expect(quoted(OTHER.id)).toEqual([])
  expect(opened()).toEqual([OPEN.id])
})

test("a file's selection offers its session by name beside a chevron that opens the picker, and leaves the chat's offer out", async () => {
  await mount(
    <>
      {editor}
      <CiteSelection sessionId={OPEN.id} />
    </>
  )
  await select(PATH)

  expect(button(addToLabel(OPEN))).not.toBeNull()
  expect(button(CITE_LABEL)).toBeNull()

  await act(async () => button(CHOOSE_SESSION)!.click())

  expect(rows()).toEqual([OPEN.id, OTHER.id])
})

test("the cite shortcut opens the picker when no session can take the selection, adding nothing", async () => {
  const { opened } = await mount(editor, [])
  await select(PATH)

  await act(async () => {
    const cited = citedRange()!
    cited.destination!(cited.context)
  })

  expect(document.querySelector(`input[aria-label="${SEARCH_SESSIONS}"]`)).not.toBeNull()
  expect(opened()).toEqual([])
})

test.each(["desktop", "phone"])("a quote from a row returns focus to its button after Escape and a pick on %s", async (layout) => {
  if (layout === "phone") spyOn(window, "matchMedia").mockImplementation((media) => ({ matches: true, media, addEventListener() {}, removeEventListener() {} }) as unknown as MediaQueryList)
  const reply: MessageItem = { type: "message", role: "agent", key: "agent:reply", text: QUOTE }
  const transcript = fixedTranscript({ ...emptySession(OPEN.id, null), entities: { [reply.key]: reply } })
  const { quoted } = await mount(
    <ServicesContext value={{ sessionId: OPEN.id }}>
      <TranscriptContext value={transcript}>
        <ChatRowMenu rowKey={reply.key} label="Reply" facts={[]} placement="gutter" />
      </TranscriptContext>
    </ServicesContext>
  )
  const trigger = document.querySelector<HTMLElement>('[data-testid="row-details"]')!
  const key = (element: Element, key: string) => element.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }))
  for (const action of ["escape", "pick"]) {
    await act(async () => void key(trigger, "Enter"))
    const quote = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((item) => item.textContent === QUOTE_ELSEWHERE)!
    await act(async () => { quote.focus(); quote.click() })
    await settleFocus()
    const search = document.querySelector(`input[aria-label="${SEARCH_SESSIONS}"]`)!
    expect(rows()).toEqual([OTHER.id])
    if (layout === "desktop") expect(document.activeElement === search).toBe(true)
    await act(async () => {
      if (action === "escape") key(search, "Escape")
      else document.querySelector<HTMLElement>(`[data-session-id="${OTHER.id}"]`)!.click()
    })
    await settleFocus()
    expect(document.activeElement === trigger).toBe(true)
    expect(quoted(OTHER.id)).toEqual(action === "escape" ? [] : [QUOTE])
  }
})

test("Quote in another session lists every session but the chat's own, and adds the quote to the one picked", async () => {
  const { quoted, opened } = await mount(
    <>
      <p data-cite={CITE_LABEL}>{QUOTE}</p>
      <CiteSelection sessionId={OPEN.id} />
    </>
  )
  await select(CITE_LABEL)

  await act(async () => button(QUOTE_ELSEWHERE)!.click())
  expect(rows()).toEqual([OTHER.id])
  await act(async () => document.querySelector<HTMLElement>(`[data-session-id="${OTHER.id}"]`)!.click())

  expect(quoted(OTHER.id)).toEqual([QUOTE])
  expect(quoted(OPEN.id)).toEqual([])
  expect(opened()).toEqual([OTHER.id])
})
