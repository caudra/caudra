import { act } from "react"
import { afterEach, expect, test } from "bun:test"

import { AgentEditor, type AgentAction } from "#web/messaging/agent-editor"
import type { MessagingSearch } from "#web/messaging/model"
import { choose, click, flush, htmlWith, mount, press, shows, testId, testIds, type, unmount } from "#web/test/spaces"
import { NO_NODE_CHAT } from "@/chat/machine/model"
import { SELF_NODE } from "@/lib/node"
import { libraryPath } from "@/library/api"
import { GENERAL, SPACE_ACCESS_PATH, type SpaceId } from "@/spaces/api"
import { scopedMemberships } from "@/spaces/names"
import { blockedBy, MODE_NAMES, SPACE_GONE } from "@/spaces/text"
import { useApp } from "@/store"
import type { AgentView, Snapshot } from "@/store/messaging"
import { CAUDRA, CLIENT, ONLY_GENERAL, RELEASE, spacesHub, TEST_SPACES, testItem, testMachine, withSpace } from "@/test/spaces"

const REMOTE = testMachine([], { spaces: { confirmed: TEST_SPACES.revision, blocked: null } })
const HUB = "hub"
const DEFINITION = {
  cwd: "/qa", model: "not-listed", profile: "old", mode: "build", permission_ceiling: "ask", inbound_policy: "auto", enabled: true,
  wake: { max_concurrent: 1, per_hour: 10 }, budget: { max_hops: 8, daily_usd: 0.001 }, topics: ["ci.*"], groups: ["jobs"], broadcasts: true,
  limits: { tools: { except: ["shell"] } },
}
const AGENT: AgentView = {
  agent: { id: "agt_qa", node: REMOTE.id, lifecycle: "active", seen_ms: 0 }, alias: { alias: "peer_qa", requires_agent_id: false },
  conversation: null, space: CLIENT, revision: { revision: 3, definition: scopedMemberships(DEFINITION, CLIENT) },
}
const DATA: Snapshot = {
  participants: [], agents: [AGENT], unread: 0, paused: false, activity: { items: [], next: null }, groups: [],
  topics: [{ name: "news", count: 0, latest_ms: null, revision: 0, archived: false, description: "" }],
  machines: [{ node: HUB, machine: "Hub", online: true, mail: true }, { node: REMOTE.id, machine: "Laptop", online: true, mail: true }],
}
const PROJECT = { id: "tool", name: "Tools", root: "/code/tools", worktrees: null, sessions: [], spaces: [RELEASE] }
const OTHER = { ...PROJECT, id: "book", name: "Handbook", root: "/code/book", spaces: [CAUDRA] }
const MODEL = { id: "a/small", name: "Small", provider: "a", providerName: "Alpha", contextWindow: 2048, efforts: [], fast: false }
const CATALOG = { defaultModel: MODEL.id, models: [MODEL, { ...MODEL, id: "a/big", name: "Big" }] }
const EMPTY = { own: [], hub: [], builtin: [] }
const DIR = { path: null, exists: false, compatibility: false }
const library = (name: string) => ({
  skills: EMPTY, commands: EMPTY, directories: { skills: DIR, profiles: DIR, commands: DIR },
  profiles: { ...EMPTY, own: [{ scope: "user", name, description: `About ${name}`, revision: "1", files: [] }] },
})
const input = (part: string) => testId(`agent-${part}`) as HTMLInputElement
const save = () => testId("agent-save") as HTMLButtonElement
const nothing = () => {}

afterEach(unmount)

function Editor({ command, search }: { command: AgentAction; search: MessagingSearch }) {
  const data = useApp((state) => state.messaging.data)
  return data && <AgentEditor data={data} search={search} command={command} go={nothing} refresh={nothing} close={nothing} compose={nothing} newTopic={nothing} />
}

async function open({ command = { action: "create" }, search = {}, at = `/spaces/${RELEASE}/agents`, access, data = DATA }: {
  command?: AgentAction; search?: MessagingSearch; at?: string; access?: (body: { part: unknown; items: string[] }) => Promise<Response>; data?: Snapshot
} = {}) {
  const items = [testItem("topic", `${RELEASE}/ci.builds`, "ci.builds", { home: RELEASE })]
  const answers = { [libraryPath(SELF_NODE)]: library("terse"), [libraryPath(REMOTE.id)]: library("review") }
  const hub = spacesHub({ items: { revision: TEST_SPACES.revision, items }, answers, write: ({ body }) => Response.json({ ...AGENT, space: (body as { space?: SpaceId }).space ?? AGENT.space }) })
  const fetch = hub.fetch
  if (access) hub.fetch = (path, options) => path === SPACE_ACCESS_PATH ? access(JSON.parse(String(options?.body))) : fetch(path, options)
  const { store, router } = await mount(hub, <Editor command={command} search={search} />, { at, nodes: [REMOTE] })
  await act(async () => store.setState({
    modelCatalog: CATALOG, nodeChats: { [REMOTE.id]: { ...NO_NODE_CHAT, models: { ...CATALOG, models: [{ ...MODEL, name: "Laptop model" }] } } },
    projectTree: [PROJECT, OTHER], nodeProjects: { [REMOTE.id]: [{ ...PROJECT, name: "Laptop tools", root: "/laptop", node: REMOTE.id }] },
    messaging: { data, error: null, updated: 1, unavailable: false },
  }))
  await flush()
  return { store, router, sent: hub.sent }
}

test("an agent starts in the open space, with the chosen topic pattern and run settings", async () => {
  const { sent } = await open()
  expect(testId("agent-editor")?.querySelector("h2")?.textContent).toContain("Release")
  await type(input("name"), "QA")
  await click(testId("agent-name-fix"))
  await click(input("folder"))
  await click(testId("agent-folder-option"))
  await click(input("topics"))
  await click(testId("agent-topics-option"))
  expect(save().disabled).toBe(true)
  await click(testIds("agent-topics-fix")[1]!)
  await choose(testId("agent-messages"), "Accept all")
  await choose(testId("agent-mode"), MODE_NAMES.auto)
  await click(testId("agent-runs"))
  await click(testId("agent-enabled"))
  for (const [part, text] of Object.entries({ atOnce: "2", perHour: "3", daily: "0", chain: "2.50", turns: "5", handovers: "7" })) await type(input(part), text)
  expect(sent).toHaveLength(0)
  await click(save())
  expect(sent[0]?.body).toEqual({ alias: "qa", node: HUB, space: RELEASE, definition: {
    cwd: PROJECT.root, model: null, profile: null, mode: "build", topics: ["ci.**"], inbound_policy: "accept", permission_ceiling: "auto", enabled: false,
    wake: { max_concurrent: 2, per_hour: 3 }, budget: { daily_usd: 0, chain_usd: 2.5, chain_turns: 5, max_hops: 7 },
  } })
})

test("the server prefix on a name neither hides a duplicate nor becomes part of the suggested name", async () => {
  const { sent } = await open({ at: `/spaces/${CLIENT}/agents` })
  await type(input("folder"), "C:/repo")
  await type(input("name"), "qa")
  expect([save().disabled, testId("agent-name-said")?.textContent]).toEqual([true, "Another agent is called @qa."])
  await type(input("name"), "@peer_new")
  await click(testId("agent-name-fix"))
  await click(save())
  expect(sent[0]?.body).toMatchObject({ alias: "new", space: CLIENT, definition: { cwd: "C:/repo" } })
})

test("a project in another space offers both corrections, and moving changes the destination without saving", async () => {
  const { sent, router } = await open()
  await type(input("folder"), OTHER.root)
  expect([testId("agent-folder-said")?.textContent, save().disabled]).toEqual(["This project belongs to Caudra.", true])
  await click(testId("agent-folder-fix"))
  expect(input("folder").value).toBe("")
  await type(input("folder"), OTHER.root)
  await click(testIds("agent-folder-fix")[1]!)
  expect(sent).toHaveLength(0)
  await click(save())
  expect(sent[0]?.body).toMatchObject({ space: CAUDRA, definition: { cwd: OTHER.root } })
  expect(router.history.location.pathname).toBe(`/spaces/${CAUDRA}/agents`)
})

test.each(["offline", "not following", "unread"])("an agent starts in the chosen space also while the projects of its machine are unavailable: %s", async (reason) => {
  const machines = DATA.machines.map((machine) => machine.node === REMOTE.id ? { ...machine, online: reason !== "offline" } : machine)
  const { store, sent } = await open({ search: { node: REMOTE.id }, data: { ...DATA, machines } })
  await act(async () => store.setState({
    nodeProjects: reason === "unread" ? {} : { [REMOTE.id]: [{ ...OTHER, node: REMOTE.id, spaces: [CLIENT] }] },
    nodeListing: { kind: "listed", nodes: [reason === "not following" ? testMachine([]) : REMOTE] },
  }))
  await type(input("folder"), OTHER.root)
  expect(testId("agent-folder-said")?.textContent).toContain("which space this folder belongs to")
  await click(save())
  expect(sent[0]?.body).toMatchObject({ node: REMOTE.id, space: RELEASE, definition: { cwd: OTHER.root } })
})

test.each([true, false])("a new agent uses the selected machine's lists and defaults, selected on the page: %s", async (onPage) => {
  const { sent } = await open({ search: onPage ? { node: REMOTE.id } : {} })
  if (!onPage) await choose(testId("agent-machine"), "Laptop")
  for (const [part, label] of [["folder", "Laptop tools"], ["model", "Laptop model"], ["profile", "About review"]] as const) {
    await click(input(part))
    const option = testIds(`agent-${part}-option`).find((row) => row.textContent?.includes(label))
    expect(!!option).toBe(true)
    await click(option!)
  }
  await click(save())
  expect(sent[0]?.body).toMatchObject({ alias: null, node: REMOTE.id, space: RELEASE, definition: {
    cwd: "/laptop", model: MODEL.id, profile: "review", inbound_policy: "hold", permission_ceiling: "ask", budget: null,
  } })
})

test("Enter takes the only model a part of a name can mean, and an unlisted one stays as it is written", async () => {
  await open()
  await type(input("model"), "big")
  await press(input("model"), "Enter")
  expect(input("model").value).toBe("a/big")
  await type(input("model"), "new-model")
  await press(input("model"), "Enter")
  expect(input("model").value).toBe("new-model")
})

test("the server marks models and profiles for this space, not another", async () => {
  const asked: unknown[] = []
  await open({ access: async (body) => {
    asked.push(body)
    return Response.json({ blocked: { "a/small": { [CLIENT]: CLIENT }, "a/big": { [RELEASE]: CAUDRA }, terse: { [RELEASE]: CAUDRA } } })
  } })
  expect(asked).toContainEqual({ part: { model: "chat" }, items: ["a/small", "a/big"] })
  expect(asked).toContainEqual({ part: "profile", items: ["builtin", "terse"] })
  for (const part of ["model", "profile"]) {
    await click(input(part))
    const options = testIds(`agent-${part}-option`)
    expect(options.map((row) => row.getAttribute("aria-disabled"))).toEqual([null, "true"])
    expect(options[1]?.textContent).toContain(blockedBy("Caudra"))
    await click(options[1]!)
    expect(input(part).value).toBe("")
  }
})

test.each([true, false])("a pending or failed access check does not block a save, pending: %s", async (pending) => {
  const { sent } = await open({ access: () => pending ? new Promise(() => {}) : Promise.resolve(new Response(null, { status: 500 })) })
  await type(input("folder"), PROJECT.root)
  await click(input("model"))
  await click(testIds("agent-model-option")[1]!)
  await click(save())
  expect(sent[0]?.body).toMatchObject({ definition: { model: "a/big" } })
})

test.each([{ max_hops: 8 }, DEFINITION.budget])("editing another space's agent keeps its revision, bare memberships and unshown settings with budget %j", async (budget) => {
  const agent = { ...AGENT, revision: { revision: 3, definition: { ...AGENT.revision!.definition, budget } } }
  const { sent } = await open({ command: { action: "edit", agent }, data: { ...DATA, agents: [agent] }, at: "/hub/messaging" })
  expect([shows("new-thing-space"), shows("agent-machine")]).toEqual([false, false])
  await type(input("model"), "other")
  await click(save())
  expect(sent[0]).toMatchObject({ method: "PATCH", path: "/api/agents/agt_qa" })
  expect(sent[0]?.body).toEqual({ revision: 3, definition: { ...DEFINITION, model: "other", budget } })
})

test("reclaim addresses the new agent and includes the retired agent ID", async () => {
  const agent = { ...AGENT, alias: null }
  const { sent } = await open({ command: { action: "reclaim", agent }, data: { ...DATA, agents: [agent] } })
  await type(document.querySelector('input[name="alias"]'), "@qa")
  await type(document.querySelector('input[name="old"]'), "agt_old")
  await act(async () => document.querySelector("form")!.requestSubmit())
  expect(sent[0]).toMatchObject({ method: "POST", path: "/api/agents/agt_qa/reclaim", body: { alias: "qa", old: "agt_old" } })
})

test("a new agent needs no space with only General and a vanished destination never falls back to General", async () => {
  const { store, sent } = await open({ at: "/hub/messaging" })
  expect(testId("new-thing-space")?.textContent).toBe("General")
  const without = await htmlWith(store, null)
  expect(await htmlWith(store, ONLY_GENERAL)).toBe(without)
  expect(shows("new-thing-space")).toBe(false)
  await htmlWith(store, TEST_SPACES)
  await type(input("folder"), "/scratch")
  await choose(testId("new-thing-space"), "Client")
  const changed = withSpace(TEST_SPACES, GENERAL, { paused: true })
  await htmlWith(store, { ...changed, spaces: changed.spaces.filter(({ id }) => id !== CLIENT) })
  expect([save().disabled, document.querySelector('[role="alert"]')?.textContent, sent]).toEqual([true, SPACE_GONE, []])
})
