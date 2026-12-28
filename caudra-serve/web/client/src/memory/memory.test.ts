import { expect, test } from "bun:test"

import { accessChange, collisionsOf } from "@/headless/use-memory-bulk"
import { addedTargets, collectionItem, draftOf, matchingNotes, patchOf, projectChoices, projectNames, saveImpact, targetProblems, targetsOf } from "@/headless/use-memory-collection"
import { localCollections, refusedOutcome } from "@/headless/use-memory-collections"
import { memberPlan, memberRows } from "@/headless/use-memory-assignments"
import { Refused } from "@/lib/api"
import { activityPath, HUB_MEMORY, type CollectionPatch, memoryClient, type MemoryCollection, type MemoryNode, type MemoryNote, type MemorySearchReply, type NoteHit, searchPath, type TargetProject } from "@/memory/api"
import { highlightParts, movedActive } from "@/memory/search"
import {
  activityActor,
  approxTokens,
  collectionLabel,
  collectionNameProblem,
  collectionTitle,
  deletedCollection,
  INVALID_NAME,
  INVALID_SUBPATH,
  localName,
  noteNameProblem,
  NOTE_NAME_REQUIRED,
  originLabel,
  outsideConfirmed,
  placementProgress,
  PROJECT_MEMORY,
  PROJECT_REQUIRED,
  projectName,
  RESERVED_NAME,
  STALE_COLLECTION,
  tokenCount,
  UNKNOWN_PROJECT,
  visibleEverywhere,
  visibleTo,
  whereShown,
} from "@/memory/text"
import { GENERAL, type ItemRef } from "@/spaces/api"
import { testNodeId } from "@/test/ids"

const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const STALE_STATUS = 412
const INVALID_STATUS = 422
const node = (id: string, label: string, memory_allowed = true): MemoryNode => ({ id, label, online: true, memory_allowed })
const collection = (id: string, extra: Partial<MemoryCollection> = {}): MemoryCollection => ({
  id, kind: "shared", description: "", belongs: "", excludes: "", sensitive: false, everywhere: false, targets: [], created_by: "operator",
  origin_node: null, created_ms: 0, updated_ms: 0, revision: 1, note_count: 0, tokens: 0, members: [], ...extra,
})

interface Sent {
  path: string
  method: string
  ifMatch: string | null
  ifNoneMatch: string | null
  body: unknown
}

function recording(answer: (sent: Sent) => Response) {
  const sent: Sent[] = []
  const client = memoryClient(async (requested, init) => {
    const headers = new Headers(init?.headers)
    const request = { path: String(requested), method: init?.method ?? "GET", ifMatch: headers.get("If-Match"), ifNoneMatch: headers.get("If-None-Match"), body: init?.body ? JSON.parse(String(init.body)) as unknown : null }
    sent.push(request)
    return answer(request)
  }, { getItem: () => "token", setItem: () => {}, removeItem: () => {} })
  return { client, sent }
}

const NOTE = { name: "deploy.md", tokens: 4, revision: 7, updated_ms: 1, origin: { kind: "external" }, body: "text" }

test("each write names what it read: a quoted revision in If-Match, or If-None-Match: * to create", async () => {
  const { client, sent } = recording((request) => (request.method === "DELETE" ? new Response(null, { status: 204 }) : request.path.endsWith("/bulk") ? Response.json({ results: [] }) : request.path.includes("/notes/") ? Response.json(NOTE) : Response.json(collection("work"))))
  await client.create({ name: "work", description: "", belongs: "", excludes: "", sensitive: false, everywhere: true, targets: [] })
  await client.change(HUB_MEMORY, "local:cHJq", 3, { description: "d" })
  await client.remove("work", 4, true, "33")
  await client.writeNote(GPU, "work", "ops/deploy.md", null, "text")
  await client.writeNote(GPU, "work", "deploy.md", 7, "text")
  await client.bulk(HUB_MEMORY, "abc", { action: "move", to: "default", items: [{ collection: "work", name: "deploy.md", revision: 7 }] })
  expect(sent.map(({ path, method, ifMatch, ifNoneMatch }) => [method, path, ifMatch ?? ifNoneMatch])).toEqual([
    ["POST", "/api/memory/collections", "*"],
    ["PATCH", "/api/memory/collections/local%3AcHJq", '"3"'],
    ["DELETE", "/api/memory/collections/work?with_notes=true", '"4"'],
    ["PUT", `/api/n/${GPU}/manage/memory/collections/work/notes/ops%2Fdeploy.md`, "*"],
    ["PUT", `/api/n/${GPU}/manage/memory/collections/work/notes/deploy.md`, '"7"'],
    ["POST", "/api/memory/bulk", '"abc"'],
  ])
  expect(sent[5]!.body).toEqual({ action: "move", to: "default", items: [{ collection: "work", name: "deploy.md", revision: 7 }] })
})

test("a stale write reads as stale words, and an invalid one names its field", async () => {
  const { client } = recording((request) => (request.method === "PATCH"
    ? Response.json({ error: "changed", kind: "stale_revision", current: {} }, { status: STALE_STATUS })
    : Response.json({ error: "A target is {project}", kind: "invalid", field: "targets" }, { status: INVALID_STATUS })))
  const stale = await client.change(HUB_MEMORY, "work", 1, { belongs: "x" }).catch((error: unknown) => error)
  expect(refusedOutcome(stale, STALE_COLLECTION)).toEqual({ done: false, message: STALE_COLLECTION, stale: true })
  const invalid = await client.create({ name: "work", description: "", belongs: "", excludes: "", sensitive: false, everywhere: false, targets: [] }).catch((error: unknown) => error)
  expect(refusedOutcome(invalid)).toEqual({ done: false, message: "A target is {project}", stale: false, field: "targets" })
})

test("a save sends only what changed, and only text for a project's own memory", () => {
  const work = collection("work", { targets: [{ project: "prj_1" }] })
  const draft = { ...draftOf(work), belongs: "deploys", targets: [{ project: " prj_1 ", subpath: "api/" }] }
  expect(patchOf(work, draft)).toEqual({ belongs: "deploys", targets: [{ project: "prj_1", subpath: "api/" }] })
  expect(patchOf(work, { ...draftOf(work), everywhere: true })).toEqual({ everywhere: true, targets: [] })
  expect(patchOf(collection("local:x", { kind: "local" }), { ...draftOf(work), sensitive: true, description: "d" })).toEqual({ description: "d" })
  expect(targetsOf({ ...draft, everywhere: true })).toEqual([])
})

test.each([
  ["prj_1", "", null],
  ["prj_1", "services/api/", null],
  ["", "", PROJECT_REQUIRED],
  ["prj_1", "/abs", INVALID_SUBPATH],
  ["prj_1", "a/../b", INVALID_SUBPATH],
  ["prj_1", "a//b", INVALID_SUBPATH],
] as const)("a target %p with folder %p reads %p", (project, subpath, problem) => {
  expect(targetProblems({ ...draftOf(collection("work")), targets: [{ project, subpath }] })).toEqual([problem])
})

const project = (id: string, name: string, aliases: string[] = [], description?: string) => ({ id, name, aliases, description })

test("project choices list the hub's projects by name, number a shared name, and keep a stored id the hub lost without showing it", () => {
  const projects = [project("prj_web000002", "web"), project("prj_api000001", "api", ["prj_merged"]), project("prj_web000001", "web")]
  const targets = [{ project: "prj_merged", subpath: "" }, { project: "prj_gone", subpath: "" }, { project: "", subpath: "" }]
  expect(projectChoices(projects, targets)).toEqual([
    { id: "prj_api000001", label: "api", known: true },
    { id: "prj_web000001", label: "web (1)", known: true },
    { id: "prj_web000002", label: "web (2)", known: true },
    { id: "prj_merged", label: "api", known: true },
    { id: "prj_gone", label: UNKNOWN_PROJECT, known: false },
  ])
  expect(projectNames(projects).get("prj_merged")).toBe("api")
})

const NOTES_OF_WEB = collection("local:web", { kind: "local", project: "web-0123456789abcdef" })
const folderOn = (node: string | null) => ({ node, local_id: "web-0123456789abcdef" })

test.each<[string, MemoryCollection, TargetProject[] | null, ItemRef | null]>([
  ["a shared collection by its name", collection("work"), null, { kind: "memory", item: "work" }],
  ["the notes of a project by the project that has their folder on the hub", NOTES_OF_WEB, [project("prj_api", "api"), { ...project("prj_web", "web"), folders: [folderOn(GPU), folderOn(null)] }], { kind: "project", item: "prj_web" }],
  ["notes by no project while only another machine has a folder of that name", NOTES_OF_WEB, [{ ...project("prj_web", "web"), folders: [folderOn(GPU)] }], { kind: "project", item: "" }],
  ["no notes until the projects are read", NOTES_OF_WEB, null, null],
])("the spaces know %s", (_, listed, projects, item) => {
  expect(collectionItem(listed, { projects })).toEqual(item)
})

test.each([
  ["their descriptions' first lines when each differs", ["Shop front\nmore", "Admin"], ["web (Shop front)", "web (Admin)"]],
  ["numbers when one lacks a description", ["Shop front", ""], ["web (1)", "web (2)"]],
  ["numbers when the descriptions match", ["Site", "Site"], ["web (1)", "web (2)"]],
] as const)("projects that share a name read %s", (_, descriptions, labels) => {
  const names = projectNames([project("prj_a", "web", [], descriptions[0]), project("prj_b", "web", [], descriptions[1])])
  expect([names.get("prj_a"), names.get("prj_b")]).toEqual([...labels])
})

test.each([
  ["deploy.md", null],
  ["ops/deploy.md", null],
  ["", NOTE_NAME_REQUIRED],
  ["../x.md", NOTE_NAME_REQUIRED],
  [".hidden.md", NOTE_NAME_REQUIRED],
] as const)("a note name %p reads %p", (name, problem) => {
  expect(noteNameProblem(name)).toBe(problem)
})

test("a move names the target's own names it would take, and the nodes that gain and lose the notes", () => {
  const source = collection("default", { members: [node(GPU, "gpu")] })
  const target = collection("work", { members: [node(NAS, "nas")] })
  expect(accessChange(source, target)).toEqual({ gain: [node(NAS, "nas")], lose: [node(GPU, "gpu")] })
  expect(collisionsOf(["a.md", "b.md"], { notes: [{ name: "b.md", tokens: 1, revision: 1, updated_ms: 0, origin: { kind: "synced" } }] })).toEqual(["b.md"])
})

test("members are by label, and a change names only nodes whose membership it flips", () => {
  const rows = memberRows({ revision: "r", assignments: [{ collection: "work", nodes: [NAS] }], nodes: [node(NAS, "nas"), node(GPU, "gpu", false)] }, "work")
  expect(rows.map((row) => [row.label, row.holds])).toEqual([["gpu", false], ["nas", true]])
  const plan = memberPlan(rows, new Map([[NAS, false], [GPU, false]]))
  expect([plan.add.map((row) => row.id), plan.remove.map((row) => row.id)]).toEqual([[], [NAS]])
})

test("local collections are by project name, and where a collection shows reads plainly", () => {
  const local = localCollections([collection("work"), collection("local:b", { kind: "local", project: "zeta-0123456789abcdef" }), collection("local:a", { kind: "local", project: "alpha-0123456789abcdef" })])
  expect(local.map(({ id }) => id)).toEqual(["local:a", "local:b"])
  expect(projectName("caudra")).toBe("caudra")
  const names: Record<string, string> = { prj_1: "caudra", prj_2: "web" }
  expect(whereShown({ everywhere: false, targets: [{ project: "prj_1", subpath: "api/" }, { project: "prj_2" }] }, (id) => names[id]!)).toBe("caudra · api/, web")
})

test("a refused write keeps no stale flag for a plain refusal", () => {
  expect(refusedOutcome(new Refused("gone", 404, { error: "gone", kind: "no_collection" }))).toEqual({ done: false, message: "No such collection.", stale: false })
})

test("a collection name keeps to its alphabet and never takes local, which names a project's own memory", () => {
  expect(collectionNameProblem("team-notes")).toBeNull()
  expect(collectionNameProblem("Team")).toBe(INVALID_NAME)
  expect(collectionNameProblem("local")).toBe(RESERVED_NAME)
})

test.each([
  ["a folder inside a bound one", { targets: [{ project: "prj_1", subpath: "api/v2/" }] }, null],
  ["a new project", { targets: [{ project: "prj_1", subpath: "api/" }, { project: "prj_2" }] }, visibleTo(3, "work", ["billing"])],
  ["every project", { everywhere: true, targets: [] }, visibleEverywhere(3, "work")],
  ["sensitive cleared", { sensitive: false }, outsideConfirmed(3, "work")],
  ["sensitive cleared with a new project", { sensitive: false, targets: [{ project: "prj_1", subpath: "api/" }, { project: "prj_2" }] }, `${visibleTo(3, "work", ["billing"])} ${outsideConfirmed(3, "work")}`],
  ["sensitive cleared and every project", { sensitive: false, everywhere: true, targets: [] }, `${visibleEverywhere(3, "work")} ${outsideConfirmed(3, "work")}`],
] satisfies [string, CollectionPatch, string | null][])("saving %s names who newly sees the notes", (_, patch, impact) => {
  expect(saveImpact(collection("work", { note_count: 3, sensitive: true, targets: [{ project: "prj_1", subpath: "api" }] }), patch, (id) => (id === "prj_2" ? "billing" : id))).toBe(impact)
})

test("an empty collection's save names no impact, and one shown everywhere adds no target", () => {
  expect(saveImpact(collection("work"), { everywhere: true }, (id) => id)).toBeNull()
  expect(addedTargets({ everywhere: true, targets: [] }, [{ project: "prj_2" }])).toEqual([])
})

const written = (name: string, updated_ms: number, extra: Partial<MemoryNote> = {}): MemoryNote => ({ name, tokens: 1, revision: 1, updated_ms, origin: { kind: "learner" }, ...extra })
const names = (rows: { note: MemoryNote }[]) => rows.map(({ note }) => note.name)

test("notes search their writer and model, and sort newest first or by name", () => {
  const notes = [written("b.md", 1), written("a.md", 2, { origin: { kind: "dream" }, model: "sonnet" }), written("c.md", 3)]
  expect(names(matchingNotes(notes, "", "updated"))).toEqual(["c.md", "a.md", "b.md"])
  expect(names(matchingNotes(notes, "", "name"))).toEqual(["a.md", "b.md", "c.md"])
  expect(names(matchingNotes(notes, "SONNET", "name"))).toEqual(["a.md"])
})

test("the note filter keeps name matches and adds the notes a content search found, in the order picked, with where it found them", () => {
  const notes = [written("deploy.md", 1), written("habits.md", 3), written("releases.md", 2)]
  const hit = (name: string, field: NoteHit["match"]["field"]): NoteHit => ({ collection: "work", name, heading: null, tokens: 1, updated_ms: 0, match: { field, text: `${name} text`, highlights: [[0, 3]] } })
  const rows = matchingNotes(notes, "deploy", "updated", [hit("releases.md", "body"), hit("deploy.md", "name"), hit("gone.md", "body")])
  expect(rows.map(({ note, match }) => [note.name, match?.field ?? null])).toEqual([["releases.md", "body"], ["deploy.md", "name"]])
  expect(names(matchingNotes(notes, "deploy", "updated"))).toEqual(["deploy.md"])
})

test.each([
  [0, "~0 tokens"],
  [1, "~1 token"],
  [850, "~850 tokens"],
  [1_234, "~1.2k tokens"],
  [1_500_000, "~1.5M tokens"],
] as const)("%p tokens read %p", (tokens, text) => {
  expect(tokenCount(tokens)).toBe(text)
})

test("a tokens column cell drops the unit its header names", () => {
  expect(approxTokens(1_234)).toBe("~1.2k")
})

test.each([
  ["plain", "deploy on tuesday", [[0, 6]], [["deploy", true], [" on tuesday", false]]],
  ["two ranges", "a deploy and a deploy", [[2, 8], [15, 21]], [["a ", false], ["deploy", true], [" and a ", false], ["deploy", true]]],
  ["after an emoji, in UTF-16 units", "🚀 deploy 🚀", [[3, 9]], [["🚀 ", false], ["deploy", true], [" 🚀", false]]],
  ["an emoji itself", "ship 🚀 now", [[5, 7]], [["ship ", false], ["🚀", true], [" now", false]]],
  ["overlapping and past the end", "deploy", [[0, 3], [2, 4], [5, 99]], [["dep", true], ["l", true], ["o", false], ["y", true]]],
  ["none", "deploy", [], [["deploy", false]]],
] as const)("highlights mark %s", (_, text, highlights, parts) => {
  expect(highlightParts(text, highlights.map(([start, end]) => [start, end])).map(({ text, marked }) => [text, marked])).toEqual(parts.map(([part, marked]) => [part, marked]))
})

test.each([
  [0, 3, "ArrowDown", 1],
  [2, 3, "ArrowDown", 0],
  [0, 3, "ArrowUp", 2],
  [1, 3, "Enter", null],
  [0, 0, "ArrowDown", null],
] as const)("from row %p of %p, %s moves to %p", (active, count, key, moved) => {
  expect(movedActive(active, count, key)).toBe(moved)
})

test("a search asks the owner's machine, scoped to one collection or space when named, and reads its reply", async () => {
  expect(searchPath(HUB_MEMORY, { q: "deploy steps" })).toBe("/api/memory/search?q=deploy+steps")
  expect(searchPath(HUB_MEMORY, { q: "x", space: GENERAL })).toBe(`/api/memory/search?q=x&space=${GENERAL}`)
  expect(searchPath(GPU, { q: "x", collection: "local:a", limit: 200 })).toBe(`/api/n/${GPU}/manage/memory/search?q=x&collection=local%3Aa&limit=200`)
  const reply: MemorySearchReply = { collections: [], notes: [{ collection: "work", name: "a.md", heading: "Deploys", tokens: 12, updated_ms: 1, match: { field: "body", text: "…tag 🚀 deploy…", highlights: [[7, 13]] } }], truncated: true }
  const { client, sent } = recording(() => Response.json(reply))
  expect(await client.search(HUB_MEMORY, { q: "deploy" })).toEqual(reply)
  expect(sent.map(({ path }) => path)).toEqual(["/api/memory/search?q=deploy"])
})

test("a project's own memory never shows its id, listed or not", () => {
  const local = collection("local:Y2F1ZHJh", { kind: "local", project: "caudra-0123456789abcdef" })
  expect(collectionLabel(local.id, [local])).toBe("caudra (Project notes)")
  expect(collectionLabel("local:Z29uZQ", [local])).toBe(PROJECT_MEMORY)
  expect(collectionLabel("work", [])).toBe("work")
  expect(deletedCollection("local:Z29uZQ")).toBe(`${PROJECT_MEMORY} (deleted)`)
})

test("two projects' own memories of one name are numbered in id order, never by their directories", () => {
  const second = collection("local:b", { kind: "local", project: "web-0123456789abcdef" })
  const first = collection("local:a", { kind: "local", project: "web-fedcba9876543210" })
  const listed = [second, first, collection("local:c", { kind: "local", project: "api-0123456789abcdef" })]
  expect(listed.map((local) => collectionTitle(local, listed))).toEqual(["web (2) (Project notes)", "web (1) (Project notes)", "api (Project notes)"])
  expect(localName(second, listed)).toBe("web (2)")
})

test("an activity entry from a server that does not say whether its note is present reads as absent", async () => {
  const entry = { at_ms: 0, collection: "work", name: "deploy.md", action: "edited", origin: { kind: "learner" } }
  const { client } = recording(() => Response.json({ entries: [entry, { ...entry, present: true }], next: null }))
  const page = await client.activity(HUB_MEMORY, { collection: null, action: null, by: null, before: null, limit: 50 })
  expect(page.entries.map(({ present }) => present)).toEqual([false, true])
})

test("activity names a placement review, a dream run and the operator, with the model that wrote it", () => {
  expect(activityActor({ origin: { kind: "learner" }, placement: true, model: "sonnet" })).toBe("Placement review · sonnet")
  expect(activityActor({ origin: { kind: "dream", run: 4 } })).toBe("Dream run 4")
  expect(activityActor({ origin: { kind: "import" } })).toBe("You")
  expect(activityActor({ origin: { kind: "learner" }, model: "sonnet" })).toBe(`${originLabel({ kind: "learner" })} · sonnet`)
})

test("activity pages by cursor, scoped to a collection, an action and a writer when each is named", () => {
  expect(activityPath(HUB_MEMORY, { collection: "local:a b", action: "moved", by: "placement", before: "c1", limit: 50 })).toBe("/api/memory/activity?collection=local%3Aa+b&action=moved&by=placement&before=c1&limit=50")
  expect(activityPath(GPU, { collection: null, action: null, by: null, before: null, limit: 50 })).toBe(`/api/n/${GPU}/manage/memory/activity?limit=50`)
})

test("placement progress names only the counts that happened", () => {
  const review = { id: 1, status: "running", total: 1200, reviewed: 1000, moved: 3, proposed: 0, skipped: 0, failed: 2 } as const
  expect(placementProgress(review)).toBe("1,000 of 1,200 reviewed · 3 moved · 2 failed")
})
