import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"

import { FIREWALLS_TAB, TEMPLATES_TAB } from "#web/computers/address"
import { ComputersPage, OFFLINE_LISTED } from "#web/computers/computers-page"
import { NEW_COMPUTER } from "#web/computers/create-dialog"
import { TemplatePage } from "#web/computers/template-page"
import { pageAddress, pageNamed } from "#web/spaces/space-pages"
import { changeElsewhere, choose, click, flush, menuOf, mount, offeredBy, pause, pickFromMenu, saidOfNewHome, shows, testId, testIds, type, unmount } from "#web/test/spaces"
import { computersPath, LAUNCH_PROTOCOL, type Computer, type FailedCreate, type Lifecycle, type RuntimeStatus } from "@/computers/api"
import { selectedLabel } from "@/computers/bulk"
import { CLONE, START_DISPOSABLE } from "@/computers/launches"
import { TEMPLATE } from "@/computers/templates"
import { UPDATES_ROUTE, updatesPath } from "@/computers/updates"
import { inSpace } from "@/env/text"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { GENERAL, SPACE_ITEMS_PATH, type SpaceId, type SpacesView } from "@/spaces/api"
import { alsoInside, COMPUTERS_AWAY, countIn, moreElsewhere, MOVE_ITEM, SPACE_GONE, STOP_SHARING } from "@/spaces/text"
import { testNodeId } from "@/test/ids"
import { CAUDRA, CLIENT, ONLY_GENERAL, RELEASE, spacesHub, TEST_SPACES, testItem, testMachine, WITHOUT_CLIENT, type SentEdit, type SpacesHub } from "@/test/spaces"

const PAGE = pageNamed("computers")
const GPU = testMachine([], { spaces: { confirmed: TEST_SPACES.revision, blocked: null } })
const APART = testMachine([], { id: testNodeId("apart"), label: "apart", spaces: { confirmed: null, blocked: "apart has spaces of its own." } })
const RUNTIME: RuntimeStatus = { installed: true, install: { state: "idle" }, failed: [] }
const NEW = "fresh"
const DRAFT = "web-dev"
const IMAGE = "docker.io/library/debian:stable"
const SHELL_COMMAND = "make test"
const NO_SPACE = "This machine does not know this space."
const NOT_FOUND = 404

const lifecycle = (kind: Lifecycle["kind"], extra: Partial<Lifecycle> = {}): Lifecycle => ({ kind, template: null, pinned: null, system: null, boot: 2, revision: 4, pending: null, deadline_ms: null, ...extra })
const computer = (name: string, extra: Partial<Computer> = {}): Computer => ({
  name, id: `cmp_${name}`, image: "ghcr.io/caudra/computer-dev-ubuntu:latest", image_id: "dev-ubuntu", image_digest: null, state: "stopped", cpus: 2, memory_mib: 4096, disk_gib: 16, next_start: null, revision: 0,
  network: "none", project: null, created_by: "user", created_ms: 1, used_ms: 0, capabilities: { desktop: false, a11y: false, user: "ubuntu" }, home_gib: 8, lifecycle: lifecycle("independent"), ...extra,
})
const WEB = computer("web")
const BRAND = computer("brand")
const RUNNER = computer("runner")
const TRAINER = computer("trainer")
const BUILDER = computer("builder")
const MADE = computer(NEW)
const TASK = computer(NEW, { lifecycle: lifecycle("disposable", { task: true }) })
const TEMPLATE_DRAFT = computer(DRAFT, { lifecycle: lifecycle("draft", { template: `cmp_${DRAFT}` }) })
const VERSION = { id: 1, template: TEMPLATE_DRAFT.id, version: 1, state: "published", parent: null, size_bytes: 1, notes: "", sealed_ms: 1, published_ms: 1, references: [] }
const FROM_DRAFT = { id: TEMPLATE_DRAFT.id, name: DRAFT, current: 1, revision: 9, created_ms: 1, source: "local", mirrors: [], systems: [VERSION] }
const BUILDS = { version: "1.0.0", protocol: 1, archives: [[7, 8]], url: "https://example.test/caudra.tar.gz", download: { state: "idle" } }

/** What a machine with a template answers while it has `computers`, and creations of others `failed`. */
const machine = (node: NodeId, computers: Computer[], failed: FailedCreate[] = []) => ({
  [computersPath(node)]: computers,
  [`${computersPath(node)}/runtime`]: { ...RUNTIME, failed },
  [`${computersPath(node)}/images`]: [],
  [`${computersPath(node)}/_templates`]: { protocol: 1, supported: true, launches: LAUNCH_PROTOCOL, templates: [FROM_DRAFT] },
})
const THIS_MACHINE = machine(SELF_NODE, [TEMPLATE_DRAFT, WEB])
/** The hub knows a computer of another machine by its ID alone, and none that no space got yet, as `runner` and `builder`. */
const LINKED = { ...machine(SELF_NODE, [WEB]), ...machine(GPU.id, [RUNNER, TRAINER]), ...machine(APART.id, [BUILDER]) }
const ITEMS = [testItem("computer", WEB.id, WEB.name, { home: CAUDRA }), testItem("computer", TRAINER.id, "", { home: RELEASE })]
/** The creation of a computer that was to belong to `space`, which a machine leaves out for General. */
const failure = (name: string, space?: SpaceId): FailedCreate => ({ id: name, name, image: IMAGE, space, error: "The disk is full.", downloaded: false })
/** A creation failed on each of those machines. */
const FAILED = { ...LINKED, ...machine(SELF_NODE, [WEB], [failure("api", CAUDRA)]), ...machine(GPU.id, [RUNNER, TRAINER], [failure("docs")]), ...machine(APART.id, [BUILDER], [failure("tests")]) }

/** Every launch makes {@link MADE}, or {@link TASK} for a command, which is done at once. */
function accept({ path, body }: SentEdit): Response {
  const { action } = (body ?? {}) as { action?: string }
  if (path.endsWith(UPDATES_ROUTE)) return Response.json({ jobs: [] })
  if (path.endsWith("/terminals")) return Response.json({ id: 7, cwd: "/home/ubuntu", command: null, exited: false, computer: NEW })
  if (action === "builds") return Response.json({ state: "builds", view: BUILDS })
  if (action === "launch") return Response.json({ state: "launched", enrollment: 1, computer: MADE })
  if (action === "job") return Response.json({ output: "", offset: 0, data: "", truncated: false, finished: true, code: 0, error: null })
  return Response.json(action === undefined ? MADE : { computer: action === "run" ? TASK : MADE })
}
const refuse = ({ path }: SentEdit) => (path.endsWith(UPDATES_ROUTE) ? Response.json({ jobs: [] }) : Response.json({ error: NO_SPACE, reason: "unknown_space" }, { status: NOT_FOUND }))

afterEach(unmount)

async function show(page: ReactNode, at: string, { nodes, ...start }: Partial<SpacesHub> & { nodes?: LinkedNode[] } = {}) {
  const hub = spacesHub({ answers: THIS_MACHINE, items: { revision: TEST_SPACES.revision, items: ITEMS }, write: accept, ...start })
  const { store, router } = await mount(hub, page, { at, nodes })
  await act(async () => store.getState().refreshSpaceItems())
  await flush()
  return { hub, store, router }
}
/** Opens the page of `space`, or the one of every space for null. */
const open = (space: SpaceId | null, start?: Parameters<typeof show>[2], search = "") => show(<ComputersPage />, `${pageAddress(PAGE, space)}${search}`, start)
/** Opens it on a hub that links a machine with its spaces and one with spaces of its own. */
const openLinked = (space: SpaceId | null, start?: Parameters<typeof show>[2], search?: string) => open(space, { answers: LINKED, nodes: [GPU, APART], ...start }, search)

/** Each machine the page shows, with its computers and what their rows say of where they are. */
const sections = () => testIds("computers-machine").map((section) => [section.dataset.node, ...testIds("computer-row", section).map((row) => [row.dataset.computer, testId("item-place", row)?.textContent])])
const listed = () => testIds("computer-row").map(({ dataset }) => dataset.computer)
const titleOf = (dialog: string) => testId(dialog)?.querySelector("h2")?.textContent
/** The space that the request for a new computer names, which is the first one the page sends. */
function askedSpace(hub: SpacesHub) {
  const request = hub.sent.find(({ path, body }) => !path.endsWith(UPDATES_ROUTE) && (body as { action?: string }).action !== "builds")
  const body = request!.body as { space?: SpaceId; request?: { space?: SpaceId } }
  return (body.request ?? body).space
}

test.each<[string, SpaceId | null, ReturnType<typeof sections>, string | undefined]>([
  ["every space", null, [[SELF_NODE, ["web", "Caudra"]], [GPU.id, ["runner", "General"], ["trainer", "Release"]], [APART.id, ["builder", undefined]]], undefined],
  ["General", GENERAL, [[SELF_NODE], [GPU.id, ["runner", undefined]]], moreElsewhere(3)],
  ["Caudra", CAUDRA, [[SELF_NODE, ["web", undefined]], [GPU.id]], `${alsoInside("Caudra")} ${countIn(1, "Release")}${moreElsewhere(2)}`],
  ["Release", RELEASE, [[SELF_NODE], [GPU.id, ["trainer", undefined]]], moreElsewhere(3)],
])("%s lists a linked machine's computers by the space they got, else in General, unless that machine has spaces of its own", async (_, space, machines, foot) => {
  await openLinked(space)

  expect([sections(), testId("page-foot")?.textContent]).toEqual([machines, foot])
})

test("no computer is said to be in a space while it cannot be read what the spaces hold", async () => {
  await openLinked(null, { down: [SPACE_ITEMS_PATH] })

  expect(sections()).toEqual([[SELF_NODE, ["web", undefined]], [GPU.id, ["runner", undefined], ["trainer", undefined]], [APART.id, ["builder", undefined]]])
})

test.each<[string, SpaceId | null, ReturnType<typeof sections>, string | undefined]>([
  ["every space", null, [[SELF_NODE, ["web", "Caudra"], ["api", undefined]], [GPU.id, ["runner", "General"], ["trainer", "Release"], ["docs", undefined]], [APART.id, ["builder", undefined], ["tests", undefined]]], undefined],
  ["General", GENERAL, [[SELF_NODE], [GPU.id, ["runner", undefined], ["docs", undefined]]], moreElsewhere(5)],
  ["Caudra", CAUDRA, [[SELF_NODE, ["web", undefined], ["api", undefined]], [GPU.id]], `${alsoInside("Caudra")} ${countIn(1, "Release")}${moreElsewhere(4)}`],
])("a creation that failed shows on the page of %s when the computer was to belong there", async (_, space, machines, foot) => {
  await openLinked(space, { answers: FAILED })

  expect([sections(), testId("page-foot")?.textContent]).toEqual([machines, foot])
})

test.each<[string, SpaceId, LinkedNode["spaces"], string]>([
  ["", GENERAL, GPU.spaces, RUNNER.name],
  [", and is not back since the hub restarted,", RELEASE, { confirmed: null, blocked: null }, TRAINER.name],
])("a linked machine that goes offline%s keeps its computers in their spaces", async (_, space, spaces, kept) => {
  const { store } = await openLinked(space)
  await act(async () => store.setState({ nodeListing: { kind: "listed", nodes: [{ ...GPU, online: false, spaces }, APART] } }))
  await flush()

  expect([sections(), testId("computers-offline")?.textContent]).toEqual([[[SELF_NODE], [GPU.id, [kept, undefined]]], OFFLINE_LISTED])
})

test("a computer that was put in a space before its machine left these spaces is in none of them, and does not move", async () => {
  const placed = testItem("computer", BUILDER.id, "", { home: CLIENT })
  const { router } = await openLinked(CLIENT, { items: { revision: TEST_SPACES.revision, items: [...ITEMS, placed] } })
  expect([sections(), shows("computers-away"), testId("page-foot")?.textContent]).toEqual([[[SELF_NODE], [GPU.id]], false, moreElsewhere(4)])

  await act(() => router.navigate({ to: pageAddress(PAGE, null), search: {} }))
  expect(sections().at(-1)).toEqual([APART.id, ["builder", undefined]])
  expect(await menuOf(testId("computer-menu", testIds("computer-row").at(-1)))).not.toContain(MOVE_ITEM)
})

test.each<[string, Computer[] | null, string[], boolean]>([
  ["a computer that no machine lists", [RUNNER], [WEB.id], true],
  ["such a computer and one that is listed", [RUNNER], [WEB.id, RUNNER.id], false],
  ["such a computer while a machine has not answered", null, [WEB.id], false],
  ["no computer", [RUNNER], [], false],
])("a space with %s says whether its computers are away", async (_, onGpu, inClient, away) => {
  const answers = { ...machine(SELF_NODE, []), ...(onGpu && machine(GPU.id, onGpu)) }
  await open(CLIENT, { answers, nodes: [GPU], items: { revision: TEST_SPACES.revision, items: inClient.map((id) => testItem("computer", id, "", { home: CLIENT })) } })

  expect(testId("computers-away")?.textContent).toBe(away ? COMPUTERS_AWAY : undefined)
})

test("a computer of a linked machine moves by its ID, under the name its machine gives it", async () => {
  const { hub } = await openLinked(GENERAL)
  await pickFromMenu(testId("computer-menu"), MOVE_ITEM)
  expect(testId("space-item-move")?.textContent).toContain(RUNNER.name)

  await choose(testId("space-item-into"), "Client")
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ items: [{ kind: "computer", item: RUNNER.id }], access: "home" })
})

test.each([TEMPLATES_TAB, FIREWALLS_TAB])("the page of a space has no tab %s, and lists its computers at an address with it", async (tab) => {
  await open(CAUDRA, {}, `?tab=${tab}`)

  expect([shows(`computers-tab-${tab}`), shows("computer-new"), listed()]).toEqual([false, true, ["web"]])
})

test("the actions on many take only what the space itself has, and what another shares with it can only be left", async () => {
  const shared = testItem("computer", BRAND.id, BRAND.name, { home: CLIENT, shared: [{ space: CAUDRA, access: "use" }] })
  const { hub } = await openLinked(CAUDRA, { answers: { ...LINKED, ...machine(SELF_NODE, [BRAND, WEB]) }, items: { revision: TEST_SPACES.revision, items: [...ITEMS, shared] } })
  const rows = testIds("computer-row")
  expect(rows.map((row) => [row.dataset.computer, shows("computer-select", row), row.getAttribute("draggable")])).toEqual([["web", true, "true"], ["brand", false, "false"]])
  expect(await menuOf(testId("computer-menu", rows[1]))).toEqual([STOP_SHARING])

  await click(testId("computers-select-all"))
  expect(testId("computers-bulk-summary")?.textContent).toContain(selectedLabel(1))
  await click(testId("computers-update-all"))
  expect(hub.sent.at(-1)).toMatchObject({ path: updatesPath(SELF_NODE), body: { action: "plan", names: [WEB.name] } })
})

test("on the page of every space the update of all names no computer, so the machine takes each it has", async () => {
  const { hub } = await open(null)
  await click(testId("computers-update-all"))

  expect(hub.sent.at(-1)?.body).toEqual({ protocol: 1, action: "plan" })
})

interface Form {
  /** The address that opens it. */
  search: string
  dialog: string
  title: string
  fill: () => Promise<unknown>
  submit: string
  failed: string
}

const linkTo = async () => {
  await choose(testId("computer-create-source"), `${DRAFT}${TEMPLATE}`)
  await type(testId("computer-create-linked-name"), NEW)
}
const FROM_IMAGE: Form = {
  search: "?create=true", dialog: "computer-create-dialog", title: NEW_COMPUTER, submit: "computer-create-submit", failed: "computer-create-failed",
  fill: async () => {
    await type(testId("computer-create-reference"), IMAGE)
    await type(testId("computer-create-name"), NEW)
  },
}
const LINKED_TO_IT: Form = { ...FROM_IMAGE, fill: linkTo, submit: "computer-create-linked-submit", failed: "computer-create-linked-failed" }
const DISPOSABLE: Form = { search: "?disposable=true", dialog: "disposable-sheet", title: START_DISPOSABLE, fill: async () => undefined, submit: "disposable-start", failed: "disposable-failed" }
const COMMAND: Form = {
  ...DISPOSABLE,
  fill: async () => {
    await click(testId("template-choice-task"))
    await type(testId("disposable-command"), SHELL_COMMAND)
  },
}
const FORMS: [string, Form][] = [
  ["from an image", FROM_IMAGE],
  ["linked to a template", LINKED_TO_IT],
  ["that starts once from a template", { ...LINKED_TO_IT, fill: async () => { await linkTo(); await click(testId("template-choice-independent")) } }],
  ["that is disposable", DISPOSABLE],
  ["for one command", COMMAND],
  ["that is disposable and runs Caudra", { ...DISPOSABLE, fill: () => click(testId("disposable-caudra")) }],
]

test.each<[string, SpacesView, SpaceId | null, string | null, boolean]>([
  ["while it is the only space", ONLY_GENERAL, null, null, false],
  ["from the page of every space", TEST_SPACES, null, null, true],
  ["from its own page", TEST_SPACES, GENERAL, "General", false],
])("a new computer goes to General %s, which the request leaves out", async (_, view, page, named, asks) => {
  const { hub } = await open(page, { view }, FROM_IMAGE.search)
  expect([titleOf(FROM_IMAGE.dialog), shows("new-thing-space")]).toEqual([inSpace(NEW_COMPUTER, named), asks])

  await FROM_IMAGE.fill()
  await click(testId(FROM_IMAGE.submit))
  expect(askedSpace(hub)).toBeUndefined()
})

test.each(FORMS)("a computer %s goes to the space of the page", async (_, { search, dialog, title, fill, submit }) => {
  const { hub } = await open(CAUDRA, {}, search)
  expect([titleOf(dialog), shows("new-thing-space")]).toEqual([inSpace(title, "Caudra"), false])

  await fill()
  await click(testId(submit))
  expect(askedSpace(hub)).toBe(CAUDRA)
})

test.each(FORMS)("a computer %s goes to the space picked on the page of every space", async (_, { search, fill, submit }) => {
  const { hub } = await open(null, {}, search)
  await choose(testId("new-thing-space"), "Client")
  await fill()
  await click(testId(submit))

  expect(askedSpace(hub)).toBe(CLIENT)
})

test.each<[string, Pick<Form, "search" | "fill" | "submit">]>([
  ...FORMS,
  ["that is a copy", { search: "", fill: () => pickFromMenu(testId("computer-menu", testIds("computer-row").at(-1)), CLONE), submit: "copy-confirm" }],
])("a computer %s does not go to a picked space that is deleted", async (_, { search, fill, submit }) => {
  const { hub, store } = await open(null, {}, search)
  await fill()
  await choose(testId("new-thing-space"), "Client")
  expect(saidOfNewHome(testId(submit))).toEqual([null, false])

  await changeElsewhere(hub, store, WITHOUT_CLIENT)
  expect(saidOfNewHome(testId(submit))).toEqual([SPACE_GONE, true])
})

test.each([["from an image", FROM_IMAGE], ["linked to a template", LINKED_TO_IT], ["that is disposable", DISPOSABLE]] as const)("a computer %s that the machine refuses for its space says why in the form, which stays open", async (_, { search, dialog, fill, submit, failed }) => {
  await open(CLIENT, { write: refuse }, search)
  await fill()
  await click(testId(submit))

  expect([shows(dialog), testId(failed)?.textContent]).toEqual([true, NO_SPACE])
})

test.each<[string, SpaceId | null, string | null, string | undefined, SpaceId | undefined]>([
  ["the space of its original, which the machine takes anyway", CAUDRA, null, undefined, undefined],
  ["that space from the page of every space too", null, null, "Caudra", undefined],
  ["another space that is picked", null, "Client", "Caudra", CLIENT],
  ["General, which the request names then", null, "General", "Caudra", GENERAL],
])("a copy goes to %s", async (_, page, picked, named, space) => {
  const { hub } = await open(page, { answers: machine(SELF_NODE, [WEB]) })
  await pickFromMenu(testId("computer-menu"), CLONE)
  expect(testId("new-thing-space")?.textContent).toBe(named)

  if (picked) await choose(testId("new-thing-space"), picked)
  await click(testId("copy-confirm"))
  expect(askedSpace(hub)).toBe(space)
})

test("on the page of a template a new computer asks for its space", async () => {
  const { hub } = await show(<TemplatePage node={SELF_NODE} id={FROM_DRAFT.id} />, `${PAGE.everything}/${SELF_NODE}/templates/${FROM_DRAFT.id}`)
  await click(testId("template-linked-new"))
  await choose(testId("new-thing-space"), "Client")
  await type(testId("template-link-name"), NEW)
  await click(testId("template-link-submit"))

  expect(askedSpace(hub)).toBe(CLIENT)
})

test("a machine with spaces of its own is asked for none, also after one was picked", async () => {
  const { hub } = await openLinked(null, {}, FROM_IMAGE.search)
  await choose(testId("new-thing-space"), "Client")
  await choose(testId("computer-create-machine"), APART.label)
  expect(shows("new-thing-space")).toBe(false)
  await FROM_IMAGE.fill()
  await click(testId(FROM_IMAGE.submit))
  expect(hub.sent.filter(({ path }) => path === computersPath(APART.id)).map(({ body }) => body)).toEqual([{ name: NEW, image: IMAGE }])
})

test("the page of a space makes computers only on machines that have it", async () => {
  await openLinked(CLIENT, {}, FROM_IMAGE.search)
  const offered = await offeredBy(testId("computer-create-machine"))

  expect([offered.length, offered.includes(GPU.label), offered.includes(APART.label)]).toEqual([2, true, false])
})

test("a command goes where its computer is moved, and is where it was started once that is gone", async () => {
  const { hub, store, router } = await open(CAUDRA, {}, COMMAND.search)
  await COMMAND.fill()
  await click(testId(COMMAND.submit))
  /** The commands on the pages of Caudra and Client, each page with what its foot says of the rest. */
  const pages = async (computers: Computer[], home?: SpaceId) => {
    hub.answers = machine(SELF_NODE, computers)
    hub.items = { revision: TEST_SPACES.revision, items: [...ITEMS, ...(home ? [testItem("computer", TASK.id, TASK.name, { home })] : [])] }
    await act(async () => void (await Promise.all([store.getState().refreshSpaceItems(), store.getState().refreshComputers(SELF_NODE)])))
    const shown: unknown[] = []
    for (const space of [CAUDRA, CLIENT]) {
      await act(() => router.navigate({ to: pageAddress(PAGE, space), search: {} }))
      await flush()
      shown.push([testIds("task-row").map((row) => row.querySelector("code")?.textContent), testId("page-foot")?.textContent])
    }
    return shown
  }

  expect(await pages([WEB, TASK], CAUDRA)).toEqual([[[SHELL_COMMAND], undefined], [[], moreElsewhere(2)]])
  expect(await pages([WEB, TASK], CLIENT)).toEqual([[[], moreElsewhere(1)], [[SHELL_COMMAND], moreElsewhere(1)]])
  expect(await pages([WEB])).toEqual([[[SHELL_COMMAND], undefined], [[], moreElsewhere(2)]])
})

test("a command on a machine with spaces of its own is in none of these spaces", async () => {
  const { router } = await openLinked(null, {}, COMMAND.search)
  await choose(testId("disposable-machine"), APART.label)
  await COMMAND.fill()
  await click(testId(COMMAND.submit))
  expect(testIds("task-row")).toHaveLength(1)

  await act(() => router.navigate({ to: pageAddress(PAGE, GENERAL), search: {} }))
  await flush()
  expect([shows("task-row"), testId("page-foot")?.textContent]).toEqual([false, moreElsewhere(4)])
})

test("a command shows on the page of the space it was started in and on that of every space", async () => {
  const { router } = await open(CAUDRA, {}, COMMAND.search)
  await COMMAND.fill()
  await click(testId(COMMAND.submit))
  const shown: number[] = []
  for (const space of [CAUDRA, GENERAL, null]) {
    await act(() => router.navigate({ to: pageAddress(PAGE, space), search: {} }))
    await flush()
    shown.push(testIds("task-row").length)
  }

  expect(shown).toEqual([1, 0, 1])
})
