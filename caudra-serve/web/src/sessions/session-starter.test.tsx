import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { OPTION_UNAVAILABLE } from "@/acp/controls"
import { MODE_BUILD, MODE_PLAN, type StartMode } from "@/acp/wire"
import type { ChatPlacement } from "@/center/model"
import type { Draft } from "@/composer/draft"
import { DEFAULT_EFFORT_NAME } from "#web/composer/pickers"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { Project } from "@/projects/api"
import SessionStarter, { CHOOSE_PLACE, PROJECT_MOVED } from "#web/sessions/session-starter"
import { DEFAULT_MODE_NOTE, START_MODE_FEATURE, type FreshWorktree } from "@/sessions/start"
import type { SpaceId } from "@/spaces/api"
import { createAppStore, StoreContext } from "@/store"
import { CAUDRA, CLIENT, RELEASE, TEST_SPACES } from "@/test/spaces"

const STARTED = "s-started"
const PROMPT = "Fix the failing build"
const APP: Project = { id: "app", root: "/work/app", name: "app", worktrees: null, sessions: [] }
const PLACEMENT: ChatPlacement = { group: "main" }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  mock.restore()
})

function mountStarter({ cwd, sends, projectTree = [APP], setup, offersIncognito }: { cwd?: string; sends?: boolean; projectTree?: Project[] | null; setup?: () => Response; offersIncognito?: boolean } = {}) {
  spyOn(globalThis, "fetch").mockImplementation((() => new Promise<Response>(() => undefined)) as unknown as typeof globalThis.fetch)
  const store = createAppStore({
    fetch: (async (path: string) => path === "/api/setup" && setup ? setup() : Response.json([])) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const newSession = mock(async (_cwd: string, _model?: string, _node?: NodeId, _placement?: ChatPlacement, _mode?: StartMode, _space?: SpaceId | null): Promise<string | null | undefined> => {
    store.setState({ activeSessionId: STARTED })
    return STARTED
  })
  const submitDraft = mock((_session: string, _draft: Draft, _delivery: string) => true)
  const setDraft = mock((_session: string, _draft: Draft) => undefined)
  const complete = mock((_session: string) => undefined)
  if (offersIncognito) spyOn(store.getState().incognito, "available").mockResolvedValue(true)
  store.setState({ connection: "online", followEvents: () => {}, refreshLooked: async () => {}, markLooked: () => {}, nodeListing: { kind: "listed", nodes: [] }, projectTree, newSession, submitDraft, setDraft, refreshProjects: async () => undefined })
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <SessionStarter place={cwd === undefined ? undefined : { cwd }} placement={PLACEMENT} sends={sends} complete={complete} offersIncognito={offersIncognito} />
      </StoreContext.Provider>
    )
  )
  return { store, container, newSession, submitDraft, setDraft, complete }
}

const chip = (container: HTMLElement) => container.querySelector('[data-testid="place-chip"]')!
const spaceChoice = (container: HTMLElement) => container.querySelector<HTMLElement>('[data-testid="starter-space"]')

function write(container: HTMLElement, text: string) {
  const field = container.querySelector<HTMLTextAreaElement>('[data-testid="starter-prompt"]')!
  const setValue = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!
  act(() => {
    setValue.call(field, text)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

async function start(container: HTMLElement) {
  await act(async () => container.querySelector<HTMLFormElement>('[data-testid="new-session-flow"] > form')!.requestSubmit())
}

test("a session starts where the tab offers, as placed, and gets what was written as its first prompt", async () => {
  const { container, newSession, submitDraft, complete } = mountStarter({ cwd: APP.root })
  write(container, `${PROMPT}\n`)

  await start(container)

  expect(newSession.mock.calls).toEqual([[APP.root, undefined, SELF_NODE, PLACEMENT, undefined, null]])
  expect(submitDraft.mock.calls).toEqual([[STARTED, { text: PROMPT, attachments: [] }, "queue"]])
  expect(complete.mock.calls).toEqual([[STARTED]])
})

const REPO = { ...APP, worktrees: [{ id: "source", root: APP.root, branch: "feature", main: false, sessions: [] }] }
const CREATED = { ...REPO.worktrees[0], id: "created", root: "/work/created", branch: "auto" }

function toggle(container: HTMLElement) {
  const button = container.querySelector<HTMLButtonElement>("button[aria-pressed]")!
  act(() => button.click())
}

test("the submit label says when starting a session also sends a prompt", () => {
  const { container } = mountStarter({ cwd: APP.root })
  const submit = container.querySelector('[data-testid="new-session"]')!
  expect(submit.textContent).toBe("Start session")
  write(container, PROMPT)
  expect(submit.textContent).toBe("Start and send")
  write(container, "  ")
  expect(submit.textContent).toBe("Start session")
})

test("choosing a fresh worktree is reversible and a failed chat retries at the created root", async () => {
  const { store, container, newSession, submitDraft } = mountStarter({ cwd: APP.root, projectTree: [REPO] })
  const create = mock(async () => CREATED)
  store.setState({ freshWorktree: create })
  write(container, PROMPT)
  toggle(container)
  toggle(container)
  expect(create).not.toHaveBeenCalled()
  toggle(container)
  newSession.mockResolvedValueOnce(null)
  await start(container)
  expect(chip(container).getAttribute("title")).toBe(CREATED.root)
  expect(submitDraft).not.toHaveBeenCalled()
  await start(container)
  expect(create).toHaveBeenCalledTimes(1)
  expect(newSession.mock.calls.map(call => call[0])).toEqual([CREATED.root, CREATED.root])
  expect(submitDraft).toHaveBeenCalledWith(STARTED, { text: PROMPT, attachments: [] }, "queue")
})

const SUGGESTED = "caudra/strong-hip-ghoul"
const nameField = (container: HTMLElement) => container.querySelector<HTMLInputElement>('[data-testid="worktree-name"]')

function rename(container: HTMLElement, name: string) {
  const field = nameField(container)!
  const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!
  act(() => {
    setValue.call(field, name)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

test("a fresh worktree takes the name the node suggests, shown and editable before it starts", async () => {
  const { store, container } = mountStarter({ cwd: APP.root, projectTree: [REPO] })
  const create = mock(async (_node: NodeId, _request: FreshWorktree) => CREATED)
  const suggest = mock(async (_node: NodeId, _project: string) => SUGGESTED)
  store.setState({ freshWorktree: create, suggestWorktreeName: suggest })
  expect(nameField(container)).toBeNull()
  await act(async () => toggle(container))
  expect(nameField(container)!.value).toBe(SUGGESTED)
  expect(suggest.mock.calls).toEqual([[SELF_NODE, REPO.id]])
  await start(container)
  expect(create.mock.calls[0]?.[1].branch).toBe(SUGGESTED)
})

test("a name typed before the suggestion arrives is kept", async () => {
  const { store, container } = mountStarter({ cwd: APP.root, projectTree: [REPO] })
  const suggestion = Promise.withResolvers<string>()
  store.setState({ suggestWorktreeName: () => suggestion.promise })
  toggle(container)
  rename(container, "mine")
  await act(async () => suggestion.resolve(SUGGESTED))
  expect(nameField(container)!.value).toBe("mine")
})

test("without a suggestion the name stays empty and is generated on creation", async () => {
  const { store, container } = mountStarter({ cwd: APP.root, projectTree: [REPO] })
  store.setState({ suggestWorktreeName: async () => { throw new Error("404 Not Found") } })
  await act(async () => toggle(container))
  expect(nameField(container)!.value).toBe("")
  expect(nameField(container)!.placeholder).toBe("Automatic")
})

test("if the chosen model disappears during creation, opening with the default uses the same checkout", async () => {
  const { store, container, newSession } = mountStarter({ projectTree: [REPO] })
  const model = { id: "custom", name: "Custom", provider: "local", contextWindow: 8192, fast: false, efforts: [] }
  const create = mock(async () => {
    store.setState({ modelCatalog: null })
    return CREATED
  })
  act(() => store.setState({ serverFeatures: ["session/new/model"], modelCatalog: { defaultModel: "other", models: [model] }, freshWorktree: create }))
  await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="starter-model"]')!.click())
  await act(async () => document.querySelector<HTMLButtonElement>('ul[aria-label="Models"] button')!.click())
  toggle(container)
  await start(container)
  expect(newSession).not.toHaveBeenCalled()
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("model is no longer available")
  act(() => container.querySelector<HTMLButtonElement>('[role="alert"] button')!.click())
  await start(container)
  expect(create).toHaveBeenCalledTimes(1)
  expect(newSession.mock.calls).toEqual([[CREATED.root, undefined, SELF_NODE, PLACEMENT, undefined, null]])
})

test("a lost creation reply does not invite a second worktree or fall back to the original", async () => {
  const { store, container, newSession } = mountStarter({ cwd: APP.root, projectTree: [REPO] })
  const create = mock(async () => { throw new TypeError("Network error") })
  store.setState({ freshWorktree: create })
  toggle(container)
  await start(container)
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("Check the list")
  await start(container)
  expect(create).toHaveBeenCalledTimes(1)
  expect(newSession).not.toHaveBeenCalled()
})

test("an interrupted start does not send after reconnecting and never creates the worktree twice", async () => {
  const { store, container, newSession } = mountStarter({ cwd: APP.root, projectTree: [REPO] })
  const pending = Promise.withResolvers<typeof CREATED>()
  const create = mock(() => pending.promise)
  store.setState({ freshWorktree: create })
  toggle(container)
  const form = container.querySelector("form")!
  act(() => { form.requestSubmit(); form.requestSubmit() })
  expect(create).toHaveBeenCalledTimes(1)
  await act(async () => {
    store.setState({ connection: "unreachable" })
    store.setState({ connection: "online" })
    pending.resolve(CREATED)
  })
  expect(newSession).not.toHaveBeenCalled()
  await start(container)
  expect(create).toHaveBeenCalledTimes(1)
  expect(newSession.mock.calls[0][0]).toBe(CREATED.root)
})

test("a chat in a fresh worktree asks for the space that was picked when it was submitted", async () => {
  const { store, container, newSession } = mountStarter({ cwd: APP.root, projectTree: [{ ...REPO, spaces: [CLIENT, RELEASE] }] })
  const created = Promise.withResolvers<typeof CREATED>()
  act(() => store.setState({ space: RELEASE, spaces: TEST_SPACES, freshWorktree: () => created.promise }))
  toggle(container)
  await start(container)
  act(() => store.setState({ space: CLIENT }))
  await act(async () => created.resolve(CREATED))

  expect(newSession.mock.calls).toEqual([[CREATED.root, undefined, SELF_NODE, PLACEMENT, undefined, RELEASE]])
})

test("a chat in a fresh worktree waits for another start when its project moves to another space meanwhile", async () => {
  const { store, container, newSession } = mountStarter({ cwd: APP.root, projectTree: [{ ...REPO, spaces: [CLIENT] }] })
  const created = Promise.withResolvers<typeof CREATED>()
  act(() => store.setState({ spaces: TEST_SPACES, freshWorktree: () => created.promise }))
  toggle(container)
  await start(container)
  act(() => store.setState({ projectTree: [{ ...REPO, worktrees: [...REPO.worktrees, CREATED], spaces: [RELEASE] }] }))
  await act(async () => created.resolve(CREATED))

  expect(newSession).not.toHaveBeenCalled()
  expect(container.querySelector('[role="alert"]')?.textContent).toBe(PROJECT_MOVED)
  expect(spaceChoice(container)?.textContent).toBe("SpaceCaudra / Release")
  await start(container)
  expect(newSession.mock.calls).toEqual([[CREATED.root, undefined, SELF_NODE, PLACEMENT, undefined, null]])
})

test("a changed source branch must be reviewed before creating a worktree", async () => {
  const { store, container, newSession } = mountStarter({ cwd: APP.root, projectTree: [REPO] })
  const create = mock(async () => CREATED)
  toggle(container)
  act(() => store.setState({ freshWorktree: create, projectTree: [{ ...REPO, worktrees: [{ ...REPO.worktrees[0], branch: "other" }] }] }))
  await start(container)
  expect(create).not.toHaveBeenCalled()
  expect(newSession).not.toHaveBeenCalled()
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("checkout changed")
})

test("switching tabs during a start keeps the prompt as a draft and still reports the started session", async () => {
  const { store, container, newSession, submitDraft, setDraft, complete } = mountStarter()
  const pending = Promise.withResolvers<string>()
  newSession.mockImplementation(() => pending.promise)
  write(container, PROMPT)
  act(() => container.querySelector("form")!.requestSubmit())
  await act(async () => {
    store.getState().openCenterTab({ kind: "chat-new", nonce: "elsewhere" }, { focus: true })
    pending.resolve(STARTED)
  })
  expect(submitDraft).not.toHaveBeenCalled()
  expect(setDraft).toHaveBeenCalledWith(STARTED, { text: PROMPT, attachments: [] })
  expect(complete).toHaveBeenCalledWith(STARTED)
})

test("Shift+Enter and composing Enter leave the starter open", async () => {
  const { container, newSession } = mountStarter()
  write(container, PROMPT)
  const input = container.querySelector("textarea")!
  for (const options of [{ shiftKey: true }, { isComposing: true }]) {
    await act(async () => { input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, ...options })) })
  }
  expect(newSession).not.toHaveBeenCalled()
  expect(input.value).toBe(PROMPT)
})

test("with nothing written the session starts without a prompt", async () => {
  const { container, submitDraft, setDraft, complete } = mountStarter({ cwd: APP.root })

  await start(container)

  expect(submitDraft).not.toHaveBeenCalled()
  expect(setDraft).not.toHaveBeenCalled()
  expect(complete.mock.calls).toEqual([[STARTED]])
})

test("a starter that does not send leaves what was written in the chat's composer", async () => {
  const { container, submitDraft, setDraft } = mountStarter({ cwd: APP.root, sends: false })
  write(container, PROMPT)

  await start(container)

  expect(submitDraft).not.toHaveBeenCalled()
  expect(setDraft.mock.calls).toEqual([[STARTED, { text: PROMPT, attachments: [] }]])
})

test("a chat the person gives up leaves what was written in the starter, without an error", async () => {
  const { container, newSession, submitDraft, complete } = mountStarter({ cwd: APP.root })
  newSession.mockResolvedValueOnce(undefined)
  write(container, PROMPT)

  await start(container)

  expect(container.querySelector<HTMLTextAreaElement>('[data-testid="starter-prompt"]')!.value).toBe(PROMPT)
  expect(container.querySelector<HTMLButtonElement>('[data-testid="new-session"]')!.disabled).toBe(false)
  expect(container.querySelectorAll('[role="alert"]')).toHaveLength(0)
  expect([submitDraft.mock.calls, complete.mock.calls]).toEqual([[], []])
})

test("the starter names the space the chat asks for, else the home of its project, and an incognito chat asks for the same one", async () => {
  const { store, container } = mountStarter({ cwd: APP.root, projectTree: [{ ...APP, spaces: [CLIENT, RELEASE] }], offersIncognito: true })
  await act(async () => store.setState({ spaces: TEST_SPACES }))
  const incognito = container.querySelector<HTMLButtonElement>('[data-testid="incognito-switch"]')!
  const named = (space: SpaceId) => {
    act(() => store.setState({ space }))
    return spaceChoice(container)?.textContent
  }

  expect([CAUDRA, RELEASE].map(named)).toEqual(["Client", "Caudra / Release"])
  act(() => incognito.click())
  expect(spaceChoice(container)?.textContent).toBe("Caudra / Release")
  await start(container)
  expect(named(CAUDRA)).toBe("Client")
  act(() => incognito.click())
  await start(container)
  expect(Object.values(store.getState().incognito.getState()).map((chat) => chat.space)).toEqual([RELEASE, undefined])
})

test.each<[string, Project[], string[]]>([
  ["a project shared with another space offers its home and that one", [{ ...APP, spaces: [CLIENT, RELEASE] }], ["Client", "Caudra / Release"]],
  ["a folder without a project goes with every space", [], ["General", "Caudra", "Caudra / Release", "Caudra / Release / Canary", "Client"]],
])("%s, and the chat opens in the one that is chosen", async (_, projectTree, offered) => {
  const { store, container, newSession } = mountStarter({ cwd: APP.root, projectTree })
  act(() => store.setState({ spaces: TEST_SPACES }))

  await enter(spaceChoice(container)!)
  expect(pickerOptions().map(option => option.textContent)).toEqual(offered)
  await enter(pickerOptions().find(option => option.textContent === "Caudra / Release")!)
  expect(spaceChoice(container)?.textContent).toBe("Caudra / Release")
  await start(container)

  expect(newSession.mock.calls).toEqual([[APP.root, undefined, SELF_NODE, PLACEMENT, undefined, RELEASE]])
})

test("a chosen space gives way to the home once the project is no longer shared with it, which then is only named", async () => {
  const { store, container, newSession } = mountStarter({ cwd: APP.root, projectTree: [{ ...APP, spaces: [CLIENT, RELEASE] }] })
  act(() => store.setState({ spaces: TEST_SPACES }))
  await enter(spaceChoice(container)!)
  await enter(pickerOptions()[1]!)

  act(() => store.setState({ projectTree: [{ ...APP, spaces: [CLIENT] }] }))
  expect(spaceChoice(container)?.textContent).toBe("SpaceClient")
  expect(spaceChoice(container)?.getAttribute("role")).toBeNull()
  await start(container)

  expect(newSession.mock.calls).toEqual([[APP.root, undefined, SELF_NODE, PLACEMENT, undefined, null]])
})

test("the starter names no space while the projects are not listed, as the chat may open in the home of one", () => {
  const { store, container } = mountStarter({ cwd: APP.root, projectTree: null })
  act(() => store.setState({ spaces: TEST_SPACES }))
  expect(spaceChoice(container) === null).toBe(true)

  act(() => store.setState({ projectTree: [{ ...APP, spaces: [CLIENT] }] }))
  expect(spaceChoice(container)?.textContent).toBe("SpaceClient")
})

test.each<[string, Project[], SpaceId | null]>([
  ["no place known", [], null],
  ["no project of the picked space", [{ ...APP, spaces: [CLIENT, RELEASE] }], CAUDRA],
])("with %s it asks for one, and cannot start until one is picked", (_, projectTree, space) => {
  const { store, container } = mountStarter({ projectTree: null })
  act(() => store.setState({ projectTree, space, spaces: TEST_SPACES }))

  expect(chip(container).textContent).toBe(CHOOSE_PLACE)
  expect(chip(container).getAttribute("aria-expanded")).toBe("true")
  expect(container.querySelector<HTMLButtonElement>('[data-testid="new-session"]')!.disabled).toBe(true)
})

test("while the places are not yet listed the picker stays closed and its chip busy, and the place they offer shows once listed", () => {
  const { store, container } = mountStarter({ projectTree: null })
  expect([chip(container).getAttribute("aria-expanded"), chip(container).getAttribute("aria-busy")]).toEqual(["false", "true"])

  act(() => store.setState({ projectTree: [APP] }))

  expect([chip(container).getAttribute("aria-expanded"), chip(container).getAttribute("aria-busy"), chip(container).getAttribute("title")]).toEqual(["false", "false", APP.root])
})

test("another checkout becoming more recent does not move the offered destination", () => {
  const { store, container } = mountStarter()
  const other = { ...APP, id: "other", root: "/work/other" }
  act(() => store.setState({ projectTree: [other, APP] }))
  expect(chip(container).getAttribute("title")).toBe(APP.root)
  act(() => store.setState({ group: { root: other.root, sessions: "other" } }))
  expect(chip(container).getAttribute("title")).toBe(other.root)
})

test("the picker that opened for want of a place stays open when a place arrives later", () => {
  const { store, container } = mountStarter({ projectTree: [] })

  act(() => store.setState({ projectTree: [APP] }))

  expect([chip(container).getAttribute("aria-expanded"), chip(container).getAttribute("title")]).toEqual(["true", APP.root])
})

const modeChip = (container: HTMLElement) => container.querySelector<HTMLElement>('[data-testid="starter-mode"]')
const OTHER = { ...APP, id: "other", root: "/work/other" }

function offerModes(store: ReturnType<typeof createAppStore>, defaults: (cwd: string) => StartMode | null) {
  const sessionDefaults = mock(async (cwd: string) => {
    const mode = defaults(cwd)
    return mode && { mode }
  })
  return act(async () => store.setState({ serverFeatures: [START_MODE_FEATURE], sessionDefaults }))
}

const enter = (element: HTMLElement) => act(async () => { element.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })) })
const pickerOptions = () => [...document.querySelectorAll<HTMLElement>('[role="option"]')]
const effortChip = (container: HTMLElement) => container.querySelector<HTMLButtonElement>('[data-testid="starter-effort"]')
const MODEL = { id: "local/a", name: "A", provider: "local", contextWindow: 8192, fast: false, efforts: ["low", "high"] }
const SECOND_MODEL = { ...MODEL, id: "local/b", name: "B", efforts: ["medium", "high"] }
const CATALOG = { defaultModel: MODEL.id, models: [MODEL, SECOND_MODEL] }

async function chooseEffort(container: HTMLElement, name: string) {
  await enter(effortChip(container)!)
  await enter(pickerOptions().find(option => option.textContent === name)!)
}

test("the starter offers the selected model's efforts and Default leaves the chat alone", async () => {
  const { store, container, newSession, submitDraft } = mountStarter({ cwd: APP.root })
  const setOption = mock(async () => OPTION_UNAVAILABLE)
  act(() => store.setState({ serverFeatures: ["session/new/model"], modelCatalog: CATALOG, setOption }))
  expect(effortChip(container)?.textContent).toBe("Effort: Default")
  await enter(effortChip(container)!)
  expect(pickerOptions().map(option => option.textContent)).toEqual(["Default", ...MODEL.efforts])
  await enter(pickerOptions()[2]!)
  expect(effortChip(container)?.textContent).toBe("Effort: high")
  await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="starter-model"]')!.click())
  await act(async () => document.querySelectorAll<HTMLButtonElement>('ul[aria-label="Models"] li button:first-child')[1]!.click())
  expect(effortChip(container)?.textContent).toBe("Effort: Default")
  await chooseEffort(container, "medium")
  await chooseEffort(container, "Default")
  expect(newSession).not.toHaveBeenCalled()
  write(container, PROMPT)
  await start(container)
  expect(newSession.mock.calls[0]?.[1]).toBe(SECOND_MODEL.id)
  expect(setOption).not.toHaveBeenCalled()
  expect(submitDraft).toHaveBeenCalledTimes(1)
})

test("Default names the effort the node opens the session on, and leaves it to the node", async () => {
  const { store, container, newSession } = mountStarter({ cwd: APP.root })
  const setOption = mock(async () => OPTION_UNAVAILABLE)
  const resolved = MODEL.efforts[0]
  act(() => store.setState({ serverFeatures: ["session/new/model"], modelCatalog: { ...CATALOG, models: [{ ...MODEL, defaultEffort: resolved }] }, setOption }))
  expect(effortChip(container)?.textContent).toBe(`Effort: ${resolved}`)
  await enter(effortChip(container)!)
  expect(pickerOptions()[0]?.textContent).toBe(`${DEFAULT_EFFORT_NAME} · ${resolved}`)
  await enter(pickerOptions().find(option => option.textContent === "high")!)
  expect(effortChip(container)?.textContent).toBe("Effort: high")
  await chooseEffort(container, `${DEFAULT_EFFORT_NAME} · ${resolved}`)
  expect(effortChip(container)?.textContent).toBe(`Effort: ${resolved}`)
  await start(container)
  expect(newSession).toHaveBeenCalledTimes(1)
  expect(setOption).not.toHaveBeenCalled()
})

test.each([true, false])("effort resets on catalog changes but survives toggling incognito with options=%s", async (options) => {
  const { store, container } = mountStarter({ cwd: APP.root, offersIncognito: true })
  spyOn(store.getState().incognito, "takesOptions").mockReturnValue(options)
  await act(async () => store.setState({ serverFeatures: ["session/new/model"], modelCatalog: CATALOG }))
  await chooseEffort(container, "high")
  act(() => store.setState({ modelCatalog: { ...CATALOG, models: [{ ...MODEL, efforts: [] }] } }))
  expect(effortChip(container)).toBeNull()
  act(() => store.setState({ modelCatalog: CATALOG }))
  expect(effortChip(container)?.textContent).toBe("Effort: Default")
  await chooseEffort(container, "high")
  const toggle = container.querySelector<HTMLButtonElement>('[data-testid="incognito-switch"]')!
  act(() => toggle.click())
  if (options) expect(effortChip(container)?.textContent).toBe("Effort: high")
  else expect(effortChip(container)).toBeNull()
  act(() => toggle.click())
  expect(effortChip(container)?.textContent).toBe("Effort: high")
})

test("effort is disabled during creation and never sends an unsupported choice", async () => {
  const { store, container, newSession, submitDraft, setDraft, complete } = mountStarter()
  const pending = Promise.withResolvers<string>()
  newSession.mockImplementation(() => pending.promise)
  act(() => store.setState({ serverFeatures: ["session/new/model"], modelCatalog: CATALOG }))
  await chooseEffort(container, "high")
  write(container, PROMPT)
  await start(container)
  expect(effortChip(container)?.disabled).toBe(true)
  await act(async () => pending.resolve(STARTED))
  expect(submitDraft).not.toHaveBeenCalled()
  expect(setDraft).toHaveBeenCalledWith(STARTED, { text: PROMPT, attachments: [] })
  expect(complete.mock.calls).toEqual([[STARTED]])
  expect(effortChip(container)?.textContent).toBe("Effort: Default")
})

async function chooseMode(container: HTMLElement, name: string) {
  await enter(modeChip(container)!)
  await enter(pickerOptions().find(option => option.textContent?.startsWith(name))!)
}

test("the mode chip offers the directory's default, and the mode chosen there is the one the session starts in", async () => {
  const { store, container, newSession } = mountStarter({ cwd: APP.root })
  await offerModes(store, () => MODE_PLAN)
  expect(modeChip(container)?.textContent).toBe("Plan")

  await enter(modeChip(container)!)
  expect(pickerOptions().map(option => option.textContent?.includes(DEFAULT_MODE_NOTE))).toEqual([true, false])
  await enter(pickerOptions()[1]!)
  expect(modeChip(container)?.textContent).toBe("Build")
  await start(container)

  expect(newSession.mock.calls).toEqual([[APP.root, undefined, SELF_NODE, PLACEMENT, MODE_BUILD, null]])
})

test("leaving the mode alone starts the session in whatever the directory's default is", async () => {
  const { store, container, newSession } = mountStarter({ cwd: APP.root })
  await offerModes(store, () => MODE_PLAN)
  await start(container)
  expect(newSession.mock.calls).toEqual([[APP.root, undefined, SELF_NODE, PLACEMENT, undefined, null]])
})

test("a mode chosen for one directory gives way to the next directory's default", async () => {
  const { store, container } = mountStarter()
  act(() => store.setState({ projectTree: [OTHER, APP] }))
  await offerModes(store, cwd => cwd === APP.root ? MODE_BUILD : MODE_PLAN)
  await chooseMode(container, "Plan")
  expect(modeChip(container)?.textContent).toBe("Plan")

  await act(async () => store.setState({ group: { root: OTHER.root, sessions: "other" } }))
  await act(async () => store.setState({ group: { root: APP.root, sessions: "app" } }))

  expect(modeChip(container)?.textContent).toBe("Build")
})

test.each<[string, string[], StartMode | null]>([
  ["a machine that takes no mode at start", [], MODE_PLAN],
  ["a default the machine does not tell", [START_MODE_FEATURE], null],
])("no mode chip shows for %s", async (_case, features, mode) => {
  const { store, container } = mountStarter({ cwd: APP.root })
  await offerModes(store, () => mode)
  await act(async () => store.setState({ serverFeatures: features }))
  expect(modeChip(container)).toBeNull()
})

test("a missing provider account blocks submit; a failed check on focus unblocks it", async () => {
  let fails = false
  const { container, newSession } = mountStarter({ cwd: APP.root, setup: () => fails ? new Response(null, { status: 503 }) : Response.json({
    model: { ready: false, provider: "anthropic", model: "claude", reason: "No provider account" },
  }) })
  await act(async () => {})
  const button = container.querySelector<HTMLButtonElement>('[data-testid="new-session"]')!
  const notice = container.querySelector('[data-testid="provider-notice"]')!
  expect(notice.textContent).toContain("anthropic")
  expect(notice.querySelector("button")?.textContent).toBe("Connect")
  expect(button.disabled).toBe(true)
  await start(container)
  expect(newSession).not.toHaveBeenCalled()
  fails = true
  await act(async () => { window.dispatchEvent(new Event("focus")) })
  expect(button.disabled).toBe(false)
  expect(container.querySelector('[data-testid="provider-notice"]')).toBeNull()
})
