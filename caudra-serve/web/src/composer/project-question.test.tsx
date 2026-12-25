import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ProjectQuestionHost } from "#web/App"
import { FEATURES, opened, OwnerAgent, until } from "#web/test/owner-agent"
import { HUB_PROJECTS_BIND_PATH, HUB_PROJECTS_PATH, HUB_PROJECTS_UNBIND_PATH, NODE_OFFLINE_KIND, REVISION_CONFLICT_KIND } from "@/hub-projects/api"
import { belongsTo, CANCEL, CHOICE_REMEMBERED, USE_GENERAL, yesUse } from "@/hub-projects/text"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { StoreContext } from "@/store"
import { testNodeId } from "@/test/ids"
import { CLIENT, RELEASE } from "@/test/spaces"

const NEW_SESSION = "session/new"
const STARTED = "s2"
const LINKED = testNodeId("linked")
const FOLDER = "/work/portal"
const LOCAL_ID = `${FOLDER}/.git`
const PROJECT = { id: "prj_1", name: "portal" }
const HOME = "Client"
const TEXT = 'this folder looks like the project "portal" in "Client"'
const ASKS = { code: -32602, message: TEXT, data: { details: TEXT, kind: "confirmProject", folder: FOLDER, localId: LOCAL_ID, project: PROJECT, space: { id: CLIENT, path: HOME } } }
const OFFLINE = "This machine is not linked now."
const UNKNOWN = "This machine has no such folder."
const NO_HUB = "This server links no machines."
const CHANGED = "The folder changed since it was read."
const decided = () => Response.json({ project: PROJECT.id })

const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const dialog = () => document.querySelector<HTMLElement>('[data-testid="project-question"]')
const buttons = () => [...dialog()!.querySelectorAll<HTMLButtonElement>("button:not([hidden], [data-fold-toggle])")]
const press = (label: string) => act(async () => buttons().find(({ textContent }) => textContent === label)!.click())
const escape = () => act(async () => void document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true })))

/** A page with a picked space, whose server asks about the folder of the chat it starts on `node` and takes the answer as `answers` say in turn. */
async function asking({ answers = [], node = SELF_NODE }: { answers?: (Response | Promise<Response>)[]; node?: NodeId } = {}) {
  const agent = new OwnerAgent()
  const sent: [string, unknown][] = []
  const [store] = await opened(agent, undefined, async (path, init) => {
    if (!path.startsWith(HUB_PROJECTS_PATH)) return Response.json({ ticket: "ticket" })
    sent.push([path, JSON.parse(String(init?.body))])
    return answers.shift()!
  })
  const refreshProjects = mock(async () => undefined)
  store.setState({ refreshProjects, space: RELEASE, projectTree: [], nodeProjects: { [LINKED]: [] } })
  agent.answers[NEW_SESSION] = { sessionId: STARTED, _meta: { caudra: { features: FEATURES } } }
  agent.refusals[NEW_SESSION] = ASKS
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  roots.push(root)
  act(() => root.render(<StoreContext.Provider value={store}><ProjectQuestionHost /></StoreContext.Provider>))
  const earlier = agent.requests(NEW_SESSION).length
  const started = store.getState().newSession(FOLDER, undefined, node)
  await until(() => dialog() !== null)
  delete agent.refusals[NEW_SESSION]
  return { asked: () => agent.requests(NEW_SESSION).slice(earlier), refreshProjects, sent, started, store }
}

const IN_PICKED_SPACE = { cwd: FOLDER, mcpServers: [], _meta: { caudra: { space: RELEASE } } }
const WHERE_THE_FOLDER_IS = { cwd: FOLDER, mcpServers: [] }

test("a chat in a folder that Caudra matched with a project waits for the person to say whether it belongs to it", async () => {
  const { asked } = await asking()

  expect([dialog()!.querySelector("h2")?.textContent, dialog()!.querySelector("p")?.textContent]).toEqual([belongsTo(FOLDER, PROJECT.name, HOME), CHOICE_REMEMBERED])
  expect(buttons().map(({ textContent }) => textContent)).toEqual([CANCEL, USE_GENERAL, yesUse(HOME)])
  expect(asked()).toEqual([IN_PICKED_SPACE])
})

test.each<[string, NodeId, string, unknown]>([
  [yesUse(HOME), SELF_NODE, HUB_PROJECTS_BIND_PATH, { node: null, local_id: LOCAL_ID, project: PROJECT.id }],
  [yesUse(HOME), LINKED, HUB_PROJECTS_BIND_PATH, { node: LINKED, local_id: LOCAL_ID, project: PROJECT.id }],
  [USE_GENERAL, SELF_NODE, HUB_PROJECTS_UNBIND_PATH, { node: null, local_id: LOCAL_ID }],
])('"%s" on %s decides the folder and starts the chat once, where the folder now belongs', async (label, node, path, body) => {
  const { asked, refreshProjects, sent, started } = await asking({ answers: [decided()], node })

  await press(label)

  expect(await started).toBe(STARTED)
  expect(sent).toEqual([[path, body]])
  expect(asked()).toEqual([IN_PICKED_SPACE, WHERE_THE_FOLDER_IS])
  expect(refreshProjects).toHaveBeenCalled()
  await until(() => dialog() === null)
})

test.each<[string, () => Promise<void>]>([[CANCEL, () => press(CANCEL)], ["Escape", escape]])("%s gives the chat up without an error", async (_, giveUp) => {
  const { asked, sent, started, store } = await asking()

  await giveUp()

  expect(await started).toBeUndefined()
  expect([store.getState().chatError, sent, asked()]).toEqual([null, [], [IN_PICKED_SPACE]])
  await until(() => dialog() === null)
})

test.each<[string, Response, string]>([
  ["a machine that is not linked now", Response.json({ error: OFFLINE, kind: NODE_OFFLINE_KIND }, { status: 409 }), OFFLINE],
  ["a folder it does not know", Response.json({ error: UNKNOWN, kind: "unknown_folder" }, { status: 404 }), UNKNOWN],
  ["a server without linked machines", new Response(NO_HUB, { status: 503 }), NO_HUB],
])("an answer refused for %s says so in the dialog, and the chat waits for the next one", async (_, refusal, message) => {
  const { asked, sent, started } = await asking({ answers: [refusal, decided()] })

  await press(yesUse(HOME))
  await until(() => dialog()!.querySelector('[role="alert"]') !== null)
  expect(dialog()!.querySelector('[role="alert"]')!.textContent).toBe(message)
  expect(asked()).toEqual([IN_PICKED_SPACE])

  await press(yesUse(HOME))
  expect(await started).toBe(STARTED)
  expect([sent.length, asked().length]).toEqual([2, 2])
})

test("a chat whose folder someone decided meanwhile starts without another question", async () => {
  const { asked, started } = await asking({ answers: [Response.json({ error: CHANGED, kind: REVISION_CONFLICT_KIND }, { status: 409 })] })

  await press(USE_GENERAL)

  expect(await started).toBe(STARTED)
  expect(asked()).toEqual([IN_PICKED_SPACE, WHERE_THE_FOLDER_IS])
})

test("while an answer is on its way the dialog takes no other", async () => {
  const answer = Promise.withResolvers<Response>()
  const { sent, started } = await asking({ answers: [answer.promise] })

  await press(yesUse(HOME))
  expect(buttons().map(({ disabled }) => disabled)).toEqual([true, true, true])
  await escape()
  expect(dialog() !== null).toBe(true)

  answer.resolve(decided())
  expect(await started).toBe(STARTED)
  expect(sent).toHaveLength(1)
})

test("a signed-out page asks nothing, and asks again once it is signed in", async () => {
  const { asked, store } = await asking()

  act(() => store.setState({ connection: "signed-out" }))
  expect(dialog() === null).toBe(true)

  act(() => store.setState({ connection: "online" }))
  await until(() => dialog() !== null)
  expect(asked()).toEqual([IN_PICKED_SPACE])
})
