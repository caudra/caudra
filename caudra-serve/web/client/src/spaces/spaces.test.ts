import { expect, test } from "bun:test"

import { PERMISSIONS_OPTION } from "@/acp/wire"
import { EVENTS_PATH, SNAPSHOT_EVENT, SPACES_EVENT, STATUS_EVENT } from "@/events/stream"
import type { LinkedNode } from "@/nodes/api"
import { ALL_SPACES, GENERAL, SPACES_PATH, spacesClient, type Allowance, type Limits, type Mode, type SpaceEdit, type SpaceId, type SpaceItem, type SetPart, type SpaceItems, type SpacesView } from "@/spaces/api"
import { choicesFor } from "@/spaces/choices"
import refusals from "@/spaces/fixtures/refusals.json"
import { allowancesOf, ancestors, askingSpace, commandsIn, countsBySpace, covering, divided, heldBy, inherited, isBySpace, limitToOpen, mayHoldComputer, modeCap, PARTS, partOf, pausedBy, spaceOf, spentShare, startSpace, within, withNames, withoutNames, withPart, type Commands, type Part } from "@/spaces/model"
import { limitPartSchema, refusalSchema, type LevelOwner, type LimitPart, type Refusal } from "@/spaces/refusal"
import { actorName, affectedText, allowWords, blockWords, HOLDS_FOR_OPEN, listText, machineNotes, NOTHING_USED, onlyInProjectsDetail, partWords, placeInSpace, quietText, READ_ONLY_GETS_AROUND, readOnlyWarning, SHELL_GETS_AROUND, spaceLabel, spaceSummary, spendText } from "@/spaces/text"
import { STATUS_RETRY_FIRST_MS, WORKING_GRACE_MS, type AppState, type TokenStorage } from "@/store"
import { activityPath, CANARY, CAUDRA, CLIENT, NEW_SPACE, NOTHING_DONE, ONLY_GENERAL, RELEASE, spacesHub, storeOn, TEST_SPACES, testItem, testMachine, testSpace, testStatus, TWO_RELEASES, withSpace, written } from "@/test/spaces"

const storage: TokenStorage = { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} }
const names = (spaces: { name: string }[]) => spaces.map(({ name }) => name)
const settled = () => new Promise((resolve) => setTimeout(resolve, 0))

/** What the store of a browser holds of the offer of Client after the chat "a" asked, where the server offers `tools`. */
async function offered(tools: string[], storage: TokenStorage) {
  const store = storeOn(spacesHub({ activity: { ...NOTHING_DONE, offer: { tools } } }), { storage })
  await store.getState().askSpaceOffer("a", CLIENT)
  return { putOff: () => store.getState().putOffSpaceOffer(CLIENT), shown: () => store.getState().spaceOffers[CLIENT] }
}

/** A stream of events whose text the test writes. */
function stream() {
  const encoder = new TextEncoder()
  let opened!: ReadableStreamDefaultController<Uint8Array>
  const response = new Response(new ReadableStream<Uint8Array>({ start: (controller) => { opened = controller } }))
  return { response, tell: (event: string, data: unknown) => opened.enqueue(encoder.encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`)), end: () => opened.close() }
}

test("a limit is inherited from each space around that sets it, the outermost first", () => {
  expect(names(ancestors(TEST_SPACES, CANARY))).toEqual(["All spaces", "Caudra", "Release"])
  expect(inherited(TEST_SPACES, CANARY, "tools").map(({ space, value }) => [space.name, value])).toEqual([["Caudra", { except: ["browser"] }], ["Release", { except: ["shell"] }]])
  expect(names(inherited(TEST_SPACES, RELEASE, "tools").map(({ space }) => space))).toEqual(["Caudra"])
  expect(names(inherited(TEST_SPACES, CLIENT, "websites").map(({ space }) => space))).toEqual(["All spaces"])
  expect(inherited(TEST_SPACES, CLIENT, "tools")).toEqual([])
})

test("a space holds itself and every space in it", () => {
  expect([...within(TEST_SPACES, CAUDRA)]).toEqual([CAUDRA, RELEASE, CANARY])
  expect(within(TEST_SPACES, ALL_SPACES).size).toBe(TEST_SPACES.spaces.length)
})

test("people choose between spaces once there is one besides General", () => {
  expect(divided(TEST_SPACES)).toBe(true)
  expect(divided({ ...TEST_SPACES, spaces: TEST_SPACES.spaces.slice(0, 2) })).toBe(false)
})

test("a pause holds the spaces in it, and the innermost of several is named", () => {
  const paused = withSpace(TEST_SPACES, CAUDRA, { paused: true })
  const holders = (view: SpacesView) => [CAUDRA, RELEASE, CANARY, CLIENT].map((id) => pausedBy(view, id)?.name)
  expect(holders(paused)).toEqual(["Caudra", "Caudra", "Caudra", undefined])
  expect(holders(withSpace(paused, RELEASE, { paused: true }))).toEqual(["Caudra", "Release", "Release", undefined])
})

test.each<[Mode | null, string[], Mode | null]>([
  ["yolo", ["auto"], "auto"],
  ["yolo", ["yolo", "ask"], "ask"],
  ["auto", ["yolo"], null],
  ["auto", ["auto"], null],
  [null, ["ask"], null],
])("sessions of a space that starts in %p on a machine that allows %j start in %p", (default_mode, modes, capped) => {
  expect(modeCap(testSpace(CLIENT, "Client", { default_mode }), testMachine(modes))).toBe(capped)
})

test("a session counts in its space and every space around it, and nowhere while undecided", () => {
  const statuses = [testStatus("a", "working", RELEASE), testStatus("b", { blocked: "question" }, CAUDRA), testStatus("c", "working", null), testStatus("d", "working"), testStatus("e", "idle", RELEASE)]
  const counts = countsBySpace(TEST_SPACES, { statuses: Object.fromEntries(statuses.map((each) => [each.session, each])), sessions: {}, unseenSessions: {} })
  expect(counts).toEqual({
    [ALL_SPACES]: { running: 2, waiting: 1 },
    [GENERAL]: { running: 1, waiting: 0 },
    [CAUDRA]: { running: 1, waiting: 1 },
    [RELEASE]: { running: 1, waiting: 0 },
    [CANARY]: { running: 0, waiting: 0 },
    [CLIENT]: { running: 0, waiting: 0 },
  })
})

test.each<[Partial<SpaceItem>, boolean]>([
  [{ home: CANARY }, true],
  [{ home: CLIENT, shared: [{ space: CANARY, access: "use" }] }, true],
  [{ home: CAUDRA, shared: [{ space: CLIENT, access: "use" }] }, false],
  [{ home: CANARY, kind: "project" }, false],
])("that Release or a space in it holds a computer, given %j, is %p", (item, held) => {
  expect(mayHoldComputer(TEST_SPACES, RELEASE, { spaceItems: { revision: 12, items: [testItem("computer", "c", "build-box", item)] }, spaceItemsError: null })).toBe(held)
})

test("a space may hold a computer once the items could not be read, and does not count as one while they are being read", () => {
  const may = (spaceItems: SpaceItems | null, spaceItemsError: string | null) => mayHoldComputer(TEST_SPACES, RELEASE, { spaceItems, spaceItemsError })
  expect([may(null, null), may(null, "down"), may({ revision: 12, items: [] }, "down")]).toEqual([false, true, true])
})

test("only a chat that asks before a tool can hear of an offer, for a space that sets no tools itself", () => {
  const sessions = (mode: Mode) => ({ a: { configOptions: [{ id: PERMISSIONS_OPTION, currentValue: mode }] } }) as unknown as AppState["sessions"]
  const asking = (mode: Mode, space?: string | null, spaces: SpacesView | null = TEST_SPACES) =>
    askingSpace({ spaces, statuses: { a: testStatus("a", "working", space) }, sessions: sessions(mode) }, "a")?.name ?? null
  expect([asking("ask", CLIENT), asking("ask")]).toEqual(["Client", "General"])
  expect([asking("auto", CLIENT), asking("yolo", CLIENT), asking("ask", null), asking("ask", RELEASE)]).toEqual([null, null, null, null])
  expect([asking("ask", CLIENT, null), asking("ask", CLIENT, { ...TEST_SPACES, used: false })]).toEqual([null, null])
  expect(askingSpace({ spaces: TEST_SPACES, statuses: {}, sessions: sessions("ask") }, "a")).toBeNull()
})

const PUSH = { tool: "shell", scope: "git push *" }
const blockedBy = (by: LevelOwner): Refusal => ({ refusal: "blocked", part: "tool", item: "shell", by })

test("what a space blocks can be allowed there, whatever the space was called then, and commands that only read before the whole shell", () => {
  const by = { space: { id: RELEASE, name: "Launch" } }
  const shell: Allowance = { part: "tool", item: "shell" }
  const allowed = (refusal: Refusal) => {
    const { space, allowances } = allowancesOf(TEST_SPACES, refusal)!
    return [space.path, ...allowances]
  }
  expect(allowed(blockedBy(by))).toEqual(["Caudra/Release", shell])
  expect(allowed({ refusal: "blocked", ...shell, by, reads: true })).toEqual(["Caudra/Release", { read_only_commands: true }, shell])
  expect(allowed({ refusal: "blocked_call", call: PUSH, by })).toEqual(["Caudra/Release", { call: PUSH }])
})

test("nothing else that the limits refused can be allowed in a space", () => {
  const allowed = refusals.map((refusal) => refusalSchema.parse(refusal)).filter((refusal) => allowancesOf(TEST_SPACES, refusal) !== null)
  expect(new Set(allowed.map(({ refusal }) => refusal))).toEqual(new Set(["blocked", "blocked_call"]))
  for (const by of [{ task: "scout" }, { agent: "reviewer" }, { space: { id: "spc_gone", name: "Release" } }]) expect(allowancesOf(TEST_SPACES, blockedBy(by))).toBeNull()
  expect(allowancesOf({ ...TEST_SPACES, managed_by: "Home hub" }, blockedBy({ space: { id: RELEASE, name: "Release" } }))).toBeNull()
})

const IN_RELEASE = { space: { id: RELEASE, name: "Release" } }
const WARNINGS: Record<string, string> = { shell: SHELL_GETS_AROUND, "read-only commands": READ_ONLY_GETS_AROUND }
const opened = (refusal: Refusal) => (isBySpace(refusal) ? limitToOpen(refusal) : undefined)

test.each<[Refusal, ReturnType<typeof opened>]>([
  [{ refusal: "unnamed", part: "repository", by: IN_RELEASE }, { edit: "repositories" }],
  [{ refusal: "unnamed", part: { model: "decision" }, by: IN_RELEASE }, { edit: "models.decisions" }],
  [{ refusal: "not_read_only", by: IN_RELEASE }, { edit: "commands" }],
  [{ refusal: "outside_projects", by: IN_RELEASE }, { edit: "changes_only_in_projects" }],
  [{ refusal: "spent", budget: { usd: 5, per: "day" }, next: "2026-12-26", by: IN_RELEASE }, { edit: "budget" }],
  [{ refusal: "unpriced", model: "local/qwen", by: IN_RELEASE }, { edit: "budget" }],
  [{ refusal: "paused", by: IN_RELEASE }, {}],
  [blockedBy(IN_RELEASE), null],
  [{ refusal: "blocked_call", call: PUSH, by: IN_RELEASE }, null],
  [{ refusal: "paused", by: { task: "scout" } }, undefined],
  [{ refusal: "gone" }, undefined],
])("the limit to change after %j is %j", (refusal, limit) => {
  expect(opened(refusal)).toEqual(limit)
})

test("every part that holds names has a limit of its own to change", () => {
  const nameless: Part[] = ["commands", "changes_only_in_projects", "effort", "budget"]
  const [plain, models] = limitPartSchema.options
  const parts: LimitPart[] = [...plain.options, ...models.shape.model.options.map((model) => ({ model }))]
  const limits = parts.map((part) => opened({ refusal: "unnamed", part, by: IN_RELEASE })?.edit)
  expect(new Set(limits)).toEqual(new Set(PARTS.filter((part) => !nameless.includes(part))))
})

test.each<[Allowance, string]>([
  [{ part: "tool", item: "shell" }, "shell"],
  [{ call: PUSH }, "shell git push *"],
  [{ read_only_commands: true }, "read-only commands"],
  [{ part: "skill", item: "shell" }, "the skill shell"],
  [{ part: "website", item: "docs.rs" }, "the website docs.rs"],
  [{ part: "provider_account", item: "work" }, "the provider account work"],
  [{ part: "profile", item: "review" }, "the prompt profile review"],
  [{ part: "mcp_server", item: "github" }, "the MCP server github"],
  [{ part: "connection", item: "github" }, "the connection github"],
  [{ part: "repository", item: "caudra/caudra" }, "the repository caudra/caudra"],
  [{ part: { model: "embedding" }, item: "openai/*" }, "the model openai/*"],
])("allowing %j is asked about %p", (allowance, named) => {
  const item = "part" in allowance ? allowance.item : named
  expect(allowWords(TEST_SPACES, spaceOf(TEST_SPACES, RELEASE)!, allowance)).toMatchObject({ item, title: `Allow ${named} in Caudra/Release?`, warning: WARNINGS[named], saved: `Release allows ${named} now.` })
})

test("offering read-only commands accounts for the outer space's limit on file changes", () => {
  const view = withSpace(TEST_SPACES, CAUDRA, { limits: { changes_only_in_projects: true } })
  const release = spaceOf(view, RELEASE)!
  const { warning } = allowWords(view, release, { read_only_commands: true })
  expect([warning, warning === READ_ONLY_GETS_AROUND]).toEqual([readOnlyWarning(view, release), false])
})

test.each<[string, SpacesView, SpaceId, string]>([
  ["General alone", ONLY_GENERAL, ALL_SPACES, "your projects"],
  ["the baseline of several spaces", TEST_SPACES, ALL_SPACES, "the projects of their space"],
  ["one of them", TEST_SPACES, CLIENT, "the projects of this space"],
])("the limit on file changes of %s says which projects it means", (_, spaces, id, projects) => {
  const view = withSpace(spaces, id, { limits: { changes_only_in_projects: true } })
  const space = spaceOf(view, id)!
  expect(onlyInProjectsDetail(view, space)).toContain(` only in ${projects} and `)
  expect(readOnlyWarning(view, space)).toContain(` change files in ${projects}, `)
})

test("what a space allows is said of its path where another space has the same name", () => {
  const words = allowWords(TWO_RELEASES, spaceOf(TWO_RELEASES, RELEASE)!, { part: "tool", item: "shell" })
  expect(words).toMatchObject({ saved: "Caudra/Release allows shell now.", unchanged: "Caudra/Release allows this already." })
})

test.each([
  [TEST_SPACES, "computer:exec", { title: "Block computer:exec in Caudra/Release?", warning: undefined, saved: "Release blocks computer:exec now.", unchanged: "Release blocks this already.", link: "Open Release" }],
  [TWO_RELEASES, "shell", { title: "Block shell in Caudra/Release?", warning: "This blocks the shell tool, not only this command.", saved: "Caudra/Release blocks shell now.", unchanged: "Caudra/Release blocks this already.", link: "Open Caudra/Release" }],
])("blocking a tool is asked about in the words of allowing it", (view, tool, words) => {
  expect(blockWords(view, spaceOf(view, RELEASE)!, tool)).toEqual({ item: tool, action: "Block", ...words })
})

test("a part goes into the document and out of it without touching the others", () => {
  const limits: Limits = { tools: { only: ["file_read"] }, models: { chat: { only: ["openai/*"] }, images: { only: [] } } }
  for (const part of PARTS) expect(partOf(withPart({}, part, partOf(limits, part)), part)).toEqual(partOf(limits, part))
  expect(withPart(limits, "models.chat", undefined)).toEqual({ tools: { only: ["file_read"] }, models: { images: { only: [] } } })
  expect(withPart(limits, "effort", "low")).toEqual({ ...limits, effort: "low" })
})

test.each<[Limits, Commands | undefined]>([
  [{}, undefined],
  [{ tools: { except: ["browser"] }, read_only_commands: false }, undefined],
  [{ tools: { only: ["file_read", "shell"] } }, undefined],
  [{ blocked: [PUSH] }, { runs: "all", blocked: [PUSH] }],
  [{ read_only_commands: true }, { runs: "read_only", blocked: [] }],
  [{ tools: { except: ["s*"] } }, { runs: "none", blocked: [] }],
  [{ tools: { only: ["file_read"] }, read_only_commands: true, blocked: [PUSH] }, { runs: "none", blocked: [PUSH] }],
])("the limits %j say of commands %j", (limits, commands) => {
  expect(partOf(limits, "commands")).toEqual(commands)
})

test.each<[Limits["tools"], Limits["tools"], Limits["tools"]]>([
  [undefined, undefined, { except: ["shell"] }],
  [{ except: ["browser"] }, { except: ["browser"] }, { except: ["browser", "shell"] }],
  [{ only: ["file_read", "shell"] }, { only: ["file_read", "shell"] }, { only: ["file_read"] }],
  [{ only: ["shell"] }, { only: ["shell"] }, { only: [] }],
  [{ only: ["file_read", "s*"] }, { only: ["file_read", "s*"] }, { only: ["file_read"] }],
  [{ except: ["browser", "s*"] }, { except: ["browser"] }, { except: ["browser", "s*"] }],
  [{ only: ["*"] }, { only: ["*"] }, { except: ["shell"] }],
  [{ except: ["*"] }, { only: ["shell"] }, { except: ["*"] }],
])("the tools %j become %j once commands run, and %j once none does", (tools, running, stopped) => {
  const others: Limits = { effort: "low", tools }
  const changed = (runs: Commands["runs"]) => withPart(others, "commands", { runs, blocked: [PUSH] })
  expect(changed("all")).toEqual({ effort: "low", blocked: [PUSH], tools: running })
  expect(changed("read_only")).toEqual({ effort: "low", blocked: [PUSH], tools: running, read_only_commands: true })
  expect(changed("none")).toEqual({ effort: "low", blocked: [PUSH], tools: stopped })
})

test("a choice of commands that is taken back leaves the limits as they were", () => {
  const starts: Limits[] = [{}, { tools: { except: ["browser"] } }, { tools: { only: ["file_read", "shell"] }, blocked: [PUSH] }, { tools: { only: ["file_read"] } }, { read_only_commands: true }]
  for (const limits of starts) {
    const own = partOf(limits, "commands")
    for (const runs of ["all", "read_only", "none"] as const) expect(withPart(withPart(limits, "commands", { runs, blocked: [PUSH] }), "commands", own)).toEqual(limits)
  }
})

test("a space gets no more commands than the ones around it, and none where the server says that its limits block the shell", () => {
  const view = withSpace(withSpace(TEST_SPACES, CAUDRA, { limits: { read_only_commands: true } }), RELEASE, { limits: { blocked: [PUSH] }, shell: true })
  expect([CAUDRA, RELEASE, CANARY, CLIENT].map((id) => commandsIn(view, id))).toEqual(["read_only", "read_only", "none", "all"])
  expect(inherited(view, CANARY, "commands").map(({ space, value }) => [space.name, value])).toEqual([["Caudra", { runs: "read_only", blocked: [] }], ["Release", { runs: "all", blocked: [PUSH] }]])
})

test("a limit this page does not know stays in the document a change sends back", async () => {
  const later = { telescopes: { only: ["hubble"] }, models: { speech: { only: [] } } }
  const hub = spacesHub({ view: withSpace(TEST_SPACES, RELEASE, { limits: later }) })
  const client = spacesClient(hub.fetch, storage)
  const { revision, spaces } = await client.spaces()
  const limits = withPart(spaces.find(({ id }) => id === RELEASE)!.limits, "models.chat", { only: [] })
  await client.write({ kind: "change", id: RELEASE, patch: { limits } }, { revision, preview: false })
  expect(hub.sent[0]?.body).toEqual({ limits: { ...later, models: { ...later.models, chat: { only: [] } } } })
})

test.each<[SpaceEdit, string, string, unknown]>([
  [{ kind: "create", space: { name: "Client", parent: GENERAL } }, "POST", SPACES_PATH, { name: "Client", parent: GENERAL }],
  [{ kind: "change", id: CLIENT, patch: { paused: true } }, "PATCH", `${SPACES_PATH}/${CLIENT}`, { paused: true }],
  [{ kind: "delete", id: CLIENT, into: GENERAL }, "DELETE", `${SPACES_PATH}/${CLIENT}?into=${GENERAL}`, undefined],
  [{ kind: "hold", id: CLIENT, items: [{ kind: "topic", item: "t" }], access: null }, "PUT", `${SPACES_PATH}/${CLIENT}/items`, { items: [{ kind: "topic", item: "t" }], access: null }],
  [{ kind: "allow", id: CLIENT, allowance: { part: { model: "chat" }, item: "a/b" } }, "POST", `${SPACES_PATH}/${CLIENT}/allow`, { part: { model: "chat" }, item: "a/b" }],
  [{ kind: "allow", id: CLIENT, allowance: { read_only_commands: true } }, "POST", `${SPACES_PATH}/${CLIENT}/allow`, { read_only_commands: true }],
  [{ kind: "block", id: CLIENT, part: "tool", item: "shell" }, "POST", `${SPACES_PATH}/${CLIENT}/block`, { part: "tool", item: "shell" }],
  [{ kind: "undo", change: 7 }, "POST", `${SPACES_PATH}/history/7/undo`, undefined],
])("%j names the revision it was made from, as a preview too", async (edit, method, path, body) => {
  const hub = spacesHub()
  const client = spacesClient(hub.fetch, storage)
  await client.write(edit, { revision: 12, preview: true })
  await client.write(edit, { revision: 13, preview: false })
  expect(hub.sent).toEqual([{ method, path, body, revision: '"12"', preview: true }, { method, path, body, revision: '"13"', preview: false }])
})

test("the whole history is asked for without a space, and older changes before the last one shown", async () => {
  const hub = spacesHub()
  const client = spacesClient(hub.fetch, storage)
  await client.history(null, null)
  await client.history(CLIENT, 40)
  expect(hub.read).toEqual([`${SPACES_PATH}/history`, `${SPACES_PATH}/history?space=${CLIENT}&before=40`])
})

test("a late answer never replaces a newer tree", async () => {
  const answers: ((view: SpacesView) => void)[] = []
  const store = storeOn({ fetch: (path) => new Promise((resolve) => { if (path === SPACES_PATH) answers.push((view) => resolve(Response.json(view))) }) })
  const older = store.getState().refreshSpaces()
  const newer = store.getState().refreshSpaces()
  answers[1]!({ ...TEST_SPACES, revision: 14 })
  await newer
  answers[0]!({ ...TEST_SPACES, revision: 13 })
  await older
  expect(store.getState().spaces?.revision).toBe(14)
})

test("an earlier answer shows until a later one comes, so a save finds what it wrote", async () => {
  const answers: ((view: SpacesView) => void)[] = []
  const store = storeOn({ fetch: (path) => new Promise((resolve) => { if (path === SPACES_PATH) answers.push((view) => resolve(Response.json(view))) }) })
  const older = store.getState().refreshSpaces()
  void store.getState().refreshSpaces()
  answers[0]!({ ...TEST_SPACES, revision: 13 })
  await older
  expect(store.getState().spaces?.revision).toBe(13)
})

test("the spaces are asked for only once the event tells of them, and again only at another revision", async () => {
  const hub = spacesHub()
  const events = stream()
  const store = storeOn({ fetch: (path, init) => (path === EVENTS_PATH ? Promise.resolve(events.response) : hub.fetch(path, init)) })
  const relisted: string[] = []
  store.setState({ hearSessions: (node) => void relisted.push(node) })
  const asked = () => hub.read.filter((path) => path.startsWith(SPACES_PATH))
  store.getState().followEvents()
  events.tell(SNAPSHOT_EVENT, [])
  events.tell(STATUS_EVENT, testStatus("a", "working", RELEASE))
  events.tell(STATUS_EVENT, testStatus("a", "idle", RELEASE))
  await settled()
  expect(store.getState().statusLive).toBe(true)
  expect([asked(), relisted]).toEqual([[], []])

  for (const revision of [12, 12, 13]) events.tell(SPACES_EVENT, { revision })
  await settled()
  expect(asked()).toEqual([SPACES_PATH, SPACES_PATH])
  expect(relisted).toHaveLength(2)
  expect(store.getState().spaces?.revision).toBe(TEST_SPACES.revision)
})

test.each([
  [true, 2],
  [false, 1],
])("spaces last seen as used: %p are read %p times once the next stream tells nothing of them", async (used, reads) => {
  const hub = spacesHub({ view: { ...TEST_SPACES, used } })
  const [first, second] = [stream(), stream()]
  const responses = [first.response, second.response]
  const timers: { run: () => void; ms: number }[] = []
  const store = storeOn(
    { fetch: (path, init) => (path === EVENTS_PATH ? Promise.resolve(responses.shift()!) : hub.fetch(path, init)) },
    { setTimeout: (run, ms) => { timers.push({ run, ms }); return () => undefined } },
  )
  store.getState().followEvents()
  first.tell(SNAPSHOT_EVENT, [])
  first.tell(SPACES_EVENT, { revision: TEST_SPACES.revision })
  await settled()
  first.end()
  await settled()
  expect(store.getState().statusLive).toBe(false)

  timers.findLast(({ ms }) => ms === STATUS_RETRY_FIRST_MS)!.run()
  second.tell(SNAPSHOT_EVENT, [])
  await settled()
  expect(store.getState().statusLive).toBe(true)
  expect(hub.read.filter((path) => path === SPACES_PATH)).toHaveLength(reads)
})

test("a page that shows the spaces reads them again when a session stops working, until it leaves", async () => {
  const hub = spacesHub()
  const events = stream()
  const timers: { run: () => void; ms: number }[] = []
  const store = storeOn(
    { fetch: (path, init) => (path === EVENTS_PATH ? Promise.resolve(events.response) : hub.fetch(path, init)) },
    { setTimeout: (run, ms) => { timers.push({ run, ms }); return () => undefined } },
  )
  const work = async (session: string) => {
    events.tell(STATUS_EVENT, testStatus(session, "working"))
    events.tell(STATUS_EVENT, testStatus(session, "idle"))
    await settled()
    timers.findLast(({ ms }) => ms === WORKING_GRACE_MS)!.run()
    await settled()
  }
  store.getState().followEvents()
  events.tell(SNAPSHOT_EVENT, [])
  await settled()
  const leave = store.getState().watchSpaces()
  await settled()
  expect(hub.read.filter((path) => path === SPACES_PATH)).toHaveLength(1)
  await work("a")
  expect(hub.read.filter((path) => path === SPACES_PATH)).toHaveLength(2)
  leave()
  await work("b")
  expect(hub.read.filter((path) => path === SPACES_PATH)).toHaveLength(2)
})

test("each chat asks once for the offer of its space, and none shows when that fails", async () => {
  const hub = spacesHub({ activity: { ...NOTHING_DONE, offer: { tools: ["shell"] } } })
  const store = storeOn(hub)
  const { askSpaceOffer } = store.getState()
  for (const session of ["a", "a", "b"]) await askSpaceOffer(session, CLIENT)
  expect([hub.read, store.getState().spaceOffers]).toEqual([[activityPath(CLIENT), activityPath(CLIENT)], { [CLIENT]: ["shell"] }])
  hub.down = [activityPath(CLIENT)]
  await askSpaceOffer("c", CLIENT)
  expect(store.getState().spaceOffers).toEqual({ [CLIENT]: null })
})

test("an offer that was put off stays away from the browser until it holds other tools", async () => {
  const kept = new Map<string, string>()
  const browser: TokenStorage = { getItem: (key) => kept.get(key) ?? null, setItem: (key, value) => void kept.set(key, value), removeItem: (key) => void kept.delete(key) }
  const { putOff, shown } = await offered(["shell"], browser)
  expect(shown()).toEqual(["shell"])
  putOff()
  expect(shown()).toBeNull()
  expect((await offered(["shell"], browser)).shown()).toBeNull()
  expect((await offered(["memory", "shell"], browser)).shown()).toEqual(["memory", "shell"])
})

test("an offer goes when it is put off in a browser that can keep nothing", async () => {
  const { putOff, shown } = await offered(["shell"], { ...storage, setItem: () => { throw new Error("full") } })
  putOff()
  expect(shown()).toBeNull()
})

test("a chat asks for the picked space where its project may be used there", () => {
  expect(startSpace(CLIENT, { spaces: [GENERAL, CLIENT] })).toBe(CLIENT)
  expect(startSpace(CLIENT, null)).toBe(CLIENT)
  expect(startSpace(CLIENT, { spaces: [GENERAL] })).toBeNull()
  expect(startSpace(CLIENT, {})).toBeNull()
  expect(startSpace(null, null)).toBeNull()
})

test.each<[Parameters<typeof partWords>[0], string]>([
  [{ except: ["shell"] }, "All except shell"],
  [{ only: ["file_read", "shell", ...Array.from({ length: 9 }, (_, index) => `tool_${index}`)] }, "Only file_read, shell and 9 more"],
  [{ only: ["a", "b", "c"] }, "Only a, b and c"],
  [{ only: [] }, "Nothing"],
  [{ except: [] }, "Everything"],
  [{ runs: "all", blocked: [PUSH] }, "All except git push *"],
  [{ runs: "read_only", blocked: [] }, "Read-only commands"],
  [{ runs: "read_only", blocked: [PUSH, { tool: "file_write", scope: "src/**" }] }, "Read-only commands, except git push * and file_write src/**"],
  [{ runs: "none", blocked: [PUSH] }, "No commands"],
  [true, "Only in projects"],
  ["medium", "medium"],
  [{ usd: 20, per: "day" }, "$20 a day"],
  [{ usd: 7.5, tokens: 5_000_000, per: "week" }, "$7.50 or 5,000,000 tokens a week"],
])("a limit of %j reads %p", (value, words) => {
  expect(partWords(value)).toBe(words)
})

test.each([
  [{ spent: { usd: 4.6, tokens: 0, per: "day" }, limits: { budget: { usd: 50, per: "day" } } }, "$4.60 of $50 today", 0.092],
  [{ spent: { usd: 9, tokens: 1_830_000, per: "week" }, limits: { budget: { tokens: 5_000_000, per: "week" } } }, "1,830,000 of 5,000,000 tokens this week", 0.366],
  [{ spent: { usd: 1, tokens: 90, per: "month" }, limits: { budget: { usd: 10, tokens: 100, per: "month" } } }, "$1.00 of $10, 90 of 100 tokens this month", 0.9],
  [{ spent: { usd: 0, tokens: 0, per: "day" }, limits: { budget: { usd: 0, tokens: 100, per: "day" } } }, "$0.00 of $0, 0 of 100 tokens today", 1],
  [{ spent: { usd: 3.1, tokens: 12, per: "month" }, limits: {} }, "$3.10 this month", null],
  [{ spent: { usd: 0, tokens: 29_876, per: "month" }, limits: {} }, "29.9k tokens this month", null],
  [{ spent: { usd: 0, tokens: 0, per: "month" }, limits: {} }, "$0.00 this month", null],
] as const)("spending of %j reads %p", (space, words, share) => {
  const view = testSpace(CLIENT, "Client", space)
  expect(spendText(view)).toBe(words)
  expect(spentShare(view)).toEqual(share)
})

test.each([
  [["caudra", "website", "docs", "infra"], {}, "caudra, website and 2 more · starts in YOLO"],
  [[], { default_mode: "auto", limits: { mcp_servers: { only: [] }, models: { chat: { only: [] } }, budget: { usd: 5, per: "day" } } }, "starts in Auto · limits MCP servers, chat models"],
  [[], { default_mode: null, limits: { read_only_commands: true, changes_only_in_projects: true } }, "limits commands, file changes"],
  [[], { default_mode: null }, ""],
] as const)("a space with the projects %j and %j is summed up as %p", (projects, space, words) => {
  expect(spaceSummary(testSpace(CLIENT, "Client", space as Partial<typeof TEST_SPACES.spaces[number]>), [...projects])).toBe(words)
})

test("a machine that does not follow the spaces says why, and one that has not heard of a pause that it still works", () => {
  const paused = withSpace(withSpace(TEST_SPACES, CAUDRA, { paused: true }), CLIENT, { name: "Shop" })
  const notes = (extra: Partial<LinkedNode>, space = RELEASE) => machineNotes(paused, space, testMachine([], extra))
  expect(notes({ spaces: { confirmed: null, blocked: "Update Caudra on gpu." } }, CLIENT)).toEqual(["Update Caudra on gpu."])
  expect(notes({ spaces: { confirmed: 12, blocked: null } })).toEqual(["Caudra is pausing this space. gpu has not confirmed revision 13 yet."])
  expect(notes({ online: false, spaces: { confirmed: 12, blocked: null } })).toEqual(["gpu is offline. It pauses this space when it connects."])
  expect([notes({ spaces: { confirmed: 13, blocked: null } }), notes({ spaces: { confirmed: 12, blocked: null } }, CLIENT), notes({ spaces: null })]).toEqual([[], [], []])
})

test("each limit offers the names it is written with", async () => {
  const model = (id: string, provider: string, providerName?: string) => ({ id, provider, providerName })
  const endpoints = [{ name: "openai", model: "gpt-6-mini" }, { name: "custom", model: "{env:MODEL}" }]
  const github = { id: "c1", integration: "github", host: "github.com", account: { login: "octo" } }
  const tools = [{ group: "", names: ["shell"] }, { group: "apps", names: ["apps", "apps:list"] }, { group: "browser", names: ["browser", "browser:open"] }, { group: "mcp", names: ["mcp", "mcp:search"] }]
  const state = {
    spacesClient: { choices: async () => ({ tools }) },
    mcpClient: { read: async () => ({ servers: [{ name: "github" }], projects: [{ servers: [{ name: "github" }, { name: "linear" }] }], projects_omitted: 0, lent: { servers: [{ name: "manuals" }] } }) },
    appsListing: null,
    refreshApps: async () => undefined,
    libraryClient: { read: async () => ({ skills: { own: [{ name: "mine" }], hub: [], builtin: ["emil"] }, profiles: { own: [], hub: [{ name: "review" }], builtin: [] } }) },
    modelCatalog: { models: [model("openai/gpt-6", "openai", "OpenAI"), model("local/qwen", "local"), model("openai/gpt-6-mini", "openai", "OpenAI")] },
    modelsClient: { read: async () => ({ decisions: { endpoints }, embeddings: { endpoints: [{ name: "custom", model: "{file:models/embed}" }] } }) },
    hubProviderAccountsClient: { fleet: async () => ({ provider_accounts: [{ provider: "anthropic", provider_name: "Anthropic", provider_account: "work" }] }) },
    refreshIntegrations: async () => undefined,
    integrations: {
      integrations: [{ id: "github", capabilities: { repositories: true } }, { id: "jira", capabilities: { repositories: false } }],
      connections: [github, { ...github, id: "c2", host: "ghe.example.com" }, { id: "c3", integration: "jira", host: "acme.atlassian.net", account: null }],
    },
    integrationsClient: { repositories: async (connection: string) => (connection === "c1" ? { items: [{ path: "caudra/caudra" }] } : Promise.reject(new Error("down"))) },
  } as unknown as AppState
  const choices = (part: Part) => choicesFor(part, () => state)
  const [shell, apps, browser, mcp] = await choices("tools")
  expect([shell, browser, mcp]).toEqual([{ group: "", names: ["shell"] }, { group: "browser", names: ["browser:open"], whole: "browser" }, { group: "mcp", names: ["mcp:search", "mcp:github", "mcp:manuals", "mcp:linear"], whole: "mcp" }])
  expect(apps).toEqual({ group: "apps", names: ["apps", "apps:list"] })
  expect((await choicesFor("tools", () => ({ ...state, appsListing: [{ name: "builds" }] }) as unknown as AppState))[1]).toEqual({ group: "apps", names: ["apps:list", "apps:builds"], whole: "apps" })
  expect(await choices("commands")).toEqual(tools)
  expect(await choices("mcp_servers")).toEqual([{ group: "", names: ["github", "manuals", "linear"] }])
  expect(await choices("skills")).toEqual([{ group: "", names: ["mine", "emil"] }])
  expect(await choices("profiles")).toEqual([{ group: "", names: ["builtin", "review"] }])
  expect(await choices("models.chat")).toEqual([{ group: "OpenAI", names: ["openai/gpt-6", "openai/gpt-6-mini"], whole: "openai/*" }, { group: "local", names: ["local/qwen"], whole: "local/*" }])
  expect(await choices("models.decisions")).toEqual([{ group: "", names: ["openai/gpt-6-mini"] }])
  expect(await choices("models.embeddings")).toEqual([{ group: "", names: [] }])
  expect(await choices("provider_accounts")).toEqual([{ group: "Anthropic", names: ["anthropic:work"], whole: "anthropic:*" }])
  expect(await choices("connections")).toEqual([{ group: "", names: ["github:octo on github.com", "github:octo on ghe.example.com", "jira:acme.atlassian.net"] }])
  expect(await choices("repositories")).toEqual([{ group: "octo on github.com", names: ["caudra/caudra"] }])
  expect(await choices("websites")).toEqual([])
})

test.each([
  { projects: [{ servers: [], problem: "unreadable" }], projects_omitted: 0 },
  { projects: [], projects_omitted: 1 },
])("while the servers of a project are not known, as in %j, the module is one choice among those that are", async (rest) => {
  const state = { spacesClient: { choices: async () => ({ tools: [{ group: "mcp", names: ["mcp"] }] }) }, mcpClient: { read: async () => ({ servers: [{ name: "github" }], ...rest }) } } as unknown as AppState
  expect(await choicesFor("tools", () => state)).toEqual([{ group: "mcp", names: ["mcp", "mcp:github"] }])
})

test.each<[SetPart, string, string[], string[]]>([
  ["tools", "browser", ["browser", "browser:open", "browser.open"], ["browsers", "a browser"]],
  ["tools", "browser:*", ["browser:open"], ["browser", "browser.open"]],
  ["models.chat", "openai/*", ["openai/gpt-6", "OpenAI/GPT-6"], ["openai", "local/openai/gpt-6"]],
  ["provider_accounts", "anthropic:*", ["anthropic:work"], ["Anthropic:work", "anthropic"]],
  ["websites", "github.com", ["github.com", "docs.github.com"], ["my-github.com", "github.com.test"]],
  ["websites", "Bücher.de.", ["bücher.de", "www.xn--bcher-kva.de"], ["buecher.de"]],
  ["skills", "a.b", ["a.b", "hub:a.b"], ["a-b", "a.b.c", "hub:a-b"]],
  ["profiles", "review", ["review", "hub:review"], ["reviews"]],
  ["profiles", "hub:review", ["hub:review"], ["review"]],
])("an entry of %s called %s holds for %j and not for %j", (part, name, held, others) => {
  expect([...held, ...others].filter(covering(part, name))).toEqual(held)
})

test("one name stands for a whole group until something in it is taken out", () => {
  const known = ["browser:click", "browser:open", "browser:type", "shell"]
  const whole = withNames("tools", ["browser:open", "shell"], ["browser"])
  expect(whole).toEqual(["browser", "shell"])
  expect(withNames("tools", whole, ["browser:open"])).toEqual(whole)
  expect(withoutNames("tools", whole, ["browser:open"], known)).toEqual(["browser:click", "browser:type", "shell"])
  expect(withoutNames("tools", whole, ["browser"], known)).toEqual(["shell"])
  expect(withoutNames("tools", ["mcp"], ["mcp:search"], ["mcp:github", "mcp:github.list_issues", "mcp:search"])).toEqual(["mcp:github"])
})

test.each<[SetPart, string[], string[], [string, string | undefined][]]>([
  ["tools", ["mcp"], ["mcp"], [["mcp:github", undefined], ["mcp:github.list_issues", "mcp:github"], ["mcp:search", undefined], ["mcp", undefined]]],
  ["tools", ["mcp:github.list_issues"], ["mcp"], [["mcp:github.list_issues", undefined]]],
  ["tools", ["mcp:*"], ["mcp"], [["mcp:github", "mcp:*"], ["mcp:github.list_issues", "mcp:*"], ["mcp:search", "mcp:*"]]],
  ["models.chat", ["openai/*"], ["openai/*"], [["openai/gpt-6", undefined], ["openai/gpt-6.1", undefined], ["openai/*", undefined]]],
  ["websites", ["bücher.de", "xn--bcher-kva.de"], [], [["bücher.de", undefined], ["xn--bcher-kva.de", undefined], ["www.bücher.de", "bücher.de"]]],
])("%s limited by %j in the groups %j can be given up by %j", (part, names, wholes, held) => {
  const items = ["mcp:github", "mcp:github.list_issues", "mcp:search", "openai/gpt-6", "openai/gpt-6.1", "bücher.de", "xn--bcher-kva.de", "www.bücher.de"]
  expect([...heldBy(part, names, items, wholes)]).toEqual(held)
})

test.each([
  [["a"], "a"],
  [["a", "b"], "a and b"],
  [["a", "b", "c"], "a, b and c"],
  [["a", "b", "c", "d"], "a, b and 2 more"],
  [[], ""],
] as const)("%j is listed as %p", (items, words) => {
  expect(listText([...items])).toBe(words)
})

test("a session that loses something, stops, or moves into a space still to be made", () => {
  const { affected } = written({ affected: [{ session: "s", name: "Fix the build", space: RELEASE, stops: false, loses: ["the tool shell", "the model openai/gpt-5"] }] })
  expect(affectedText(affected[0]!, "Caudra/Release")).toBe("Fix the build in Caudra/Release loses the tool shell and the model openai/gpt-5.")
  expect(affectedText({ ...affected[0]!, stops: true }, "Caudra/Release")).toBe("Fix the build in Caudra/Release stops.")
  expect(affectedText({ ...affected[0]!, stops: true })).toBe("Fix the build stops.")
  expect(affectedText({ ...affected[0]!, name: "", stops: true }, "Client")).toBe("Untitled session in Client stops.")
})

test("only a part whose use sessions record says that none of them used it", () => {
  expect(PARTS.filter((part) => quietText(part) === NOTHING_USED)).toEqual(["tools", "mcp_servers", "models.chat", "models.decisions", "models.embeddings", "models.images"])
  expect(quietText("websites")).toBe(HOLDS_FOR_OPEN)
})

test.each([
  ["web:Living room laptop", "Living room laptop"],
  ["cli", "Command line"],
  ["tui", "Terminal"],
  ["agent:x", "Caudra"],
])("the actor %s reads %p", (actor, name) => {
  expect(actorName(actor)).toBe(name)
})

test("a space goes by its name, and by its path where another space has the same name", () => {
  const labels = (view: SpacesView) => [RELEASE, NEW_SPACE, CLIENT].map((id) => spaceLabel(view, id))
  expect(labels(TEST_SPACES)).toEqual(["Release", undefined, "Client"])
  expect(labels(TWO_RELEASES)).toEqual(["Caudra/Release", "Client/Release", "Client"])
})

test("a place is named after its space, unless that is General or not known", () => {
  expect(placeInSpace(TEST_SPACES, RELEASE, "caudra")).toBe("Release · caudra")
  for (const space of [GENERAL, null, undefined, "spc_gone"]) expect(placeInSpace(TEST_SPACES, space, "caudra")).toBe("caudra")
  expect(placeInSpace(null, RELEASE, "caudra")).toBe("caudra")
})
