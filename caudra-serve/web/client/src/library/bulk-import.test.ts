import { expect, test } from "bun:test"

import { assignAfter, bulkRequest, bulkRows } from "@/headless/use-library-bulk"
import { importClashes, importOne, importPlanned, resolutionFor, type ImportItem } from "@/headless/use-library-import"
import { blockingProblems, draftFiles, draftPlanned, draftsOf, saveOne, uploadBody, uploadProblems, type Draft } from "@/headless/use-library-upload"
import { planProblems, suggestedName, type Existing, type Planned } from "@/library/clashes"
import type { BulkRequest, HubLibraryEntry, LibraryClient, Proposal, UnpackReply } from "@/library/api"
import { INVALID_ENTRY_NAME, NAME_IN_BATCH, NAME_IN_TARGET, REPLACED_TWICE, REPLACE_OTHER_KIND, refusalWords } from "@/library/text"
import { Refused } from "@/lib/api"
import { testNodeId } from "@/test/ids"

const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const STALE_STATUS = 412
const SKILL_TEXT = "---\nname: review\ndescription: Reviews\n---\nRead.\n"
const TOO_LARGE = "A skill holds at most 8 MiB"
const MISNAMED = "SKILL.md names another skill"

const existing = (id: string, kind: Existing["kind"], name: string, own = false): Existing => ({ id, kind, name, revision: `rev-${id}`, own })
const planned = (key: string, kind: Planned["kind"], name: string, extra: Partial<Planned> = {}): Planned => ({ key, kind, name, skip: false, replace: null, ...extra })
const item = (node: typeof GPU, label: string, kind: ImportItem["kind"], name: string): ImportItem => ({ key: `${node}:${kind}:${name}`, node, label, kind, name })

test("a plan is refused where the server would refuse it: a bad name, a name taken in the target or earlier in the batch, a skill beside a command of its name, or a replace twice or of another kind", () => {
  const library = [existing("lib_review", "skills", "review"), existing("own:command:deploy", "commands", "deploy", true)]
  const problems = planProblems([
    planned("bad", "skills", ".hidden"),
    planned("taken", "skills", "review"),
    planned("cross", "skills", "deploy"),
    planned("first", "commands", "lint"),
    planned("second", "skills", "lint"),
    planned("profile", "profiles", "lint"),
    planned("over", "skills", "review", { replace: library[0]! }),
    planned("again", "skills", "review", { replace: library[0]! }),
    planned("kind", "profiles", "deploy", { replace: library[1]! }),
    planned("left", "skills", "review", { skip: true }),
  ], library, true)
  expect(Object.fromEntries(problems)).toEqual({
    bad: INVALID_ENTRY_NAME,
    taken: NAME_IN_TARGET,
    cross: NAME_IN_TARGET,
    second: NAME_IN_BATCH,
    again: REPLACED_TWICE,
    kind: REPLACE_OTHER_KIND,
  })
  expect(planProblems([planned("cross", "skills", "deploy")], library, false).size).toBe(0)
})

test("a rename names the node in a name every kind takes", () => {
  expect(suggestedName("review", "Library Box #2")).toBe("review-library-box-2")
  expect(suggestedName("review", "!!!")).toBe("review")
})

test("an import clashes with the library and with an earlier node of the name, and settles each clash as chosen", () => {
  const library = [existing("lib_review", "skills", "review")]
  const items = [item(GPU, "gpu", "skills", "review"), item(NAS, "nas", "skills", "review"), item(NAS, "nas", "commands", "lint"), item(GPU, "gpu", "skills", "lint")]
  const clashes = importClashes(items, library)
  expect(Object.fromEntries(clashes)).toEqual({
    [items[0]!.key]: { existing: library[0] },
    [items[1]!.key]: { existing: library[0], node: "gpu" },
    [items[3]!.key]: { node: "nas" },
  })
  expect(resolutionFor(items[3]!, clashes.get(items[3]!.key)!, "replace")).toEqual({ choice: "skip", rename: "lint-gpu" })

  const resolutions = new Map([
    [items[0]!.key, resolutionFor(items[0]!, clashes.get(items[0]!.key)!, "replace")],
    [items[1]!.key, resolutionFor(items[1]!, clashes.get(items[1]!.key)!, "rename")],
    [items[3]!.key, { choice: "rename" as const, rename: " lint-gpu " }],
  ])
  const plans = importPlanned(items, clashes, resolutions)
  expect(plans.map((plan) => [plan.name, plan.skip, plan.replace?.id ?? null])).toEqual([
    ["review", false, "lib_review"],
    ["review-nas", false, null],
    ["lint", false, null],
    ["lint-gpu", false, null],
  ])
  expect(planProblems(plans, library, true).size).toBe(0)
})

function importing(answer: (body: unknown) => Promise<HubLibraryEntry>) {
  const sent: unknown[] = []
  const client = {
    importEntry: (node: string, kind: string, name: string, options: unknown) => {
      const body = { node, kind, name, options }
      sent.push(body)
      return answer(body)
    },
  } as unknown as LibraryClient
  return { client, sent }
}

const listed = (id: string): HubLibraryEntry => ({ id, kind: "skill", name: "review", revision: "1", source: "library", all_nodes: true, holders: [] })

test("an import replaces into the entry at the revision read, adds the rest under their names to every node as chosen, and says why one failed", async () => {
  const { client, sent } = importing(async () => listed("lib_new"))
  const review = item(GPU, "gpu", "skills", "review")
  const over = existing("lib_review", "skills", "review")
  expect(await importOne(client, review, planned(review.key, "skills", "review", { replace: over }), true)).toEqual({ key: review.key, outcome: "replaced", id: "lib_new" })
  expect(await importOne(client, review, planned(review.key, "skills", "review-gpu"), false)).toEqual({ key: review.key, outcome: "created", id: "lib_new" })
  expect(await importOne(client, review, planned(review.key, "skills", "review", { skip: true }), true)).toEqual({ key: review.key, outcome: "skipped" })
  expect(sent).toEqual([
    { node: GPU, kind: "skill", name: "review", options: { into: { id: "lib_review", revision: "rev-lib_review" } } },
    { node: GPU, kind: "skill", name: "review", options: { rename: "review-gpu", allNodes: false } },
  ])
  const refusing = importing(async () => { throw new Refused("taken", 409, { error: "taken", kind: "name_conflict", id: "own:skill:review" }) })
  expect(await importOne(refusing.client, review, planned(review.key, "skills", "review"), true)).toEqual({ key: review.key, outcome: "failed", reason: refusalWords("name_conflict") })
})

const file = (name: string, text: string, type = "") => ({ name, type, arrayBuffer: async () => new TextEncoder().encode(text).buffer as ArrayBuffer })

test("an upload sends one zip as it is, and files or a folder each by its picked path in base64", async () => {
  const zip = await uploadBody([{ path: "skills.zip", file: file("skills.zip", "PK") }])
  expect("zip" in zip && (await zip.zip.text())).toBe("PK")
  expect(await uploadBody([{ path: "picked/review/SKILL.md", file: file("SKILL.md", SKILL_TEXT) }, { path: "notes.zip", file: file("notes.zip", "PK", "application/zip") }])).toEqual({
    files: [
      { path: "picked/review/SKILL.md", content: Buffer.from(SKILL_TEXT).toString("base64") },
      { path: "notes.zip", content: Buffer.from("PK").toString("base64") },
    ],
  })
})

const proposal = (kind: Proposal["kind"], name: string, problems: Proposal["problems"] = []): Proposal =>
  ({ kind, name, source: `${name}`, files: [{ path: kind === "skill" ? "SKILL.md" : `${name}.md`, size: 1, executable: false, binary: false, content: SKILL_TEXT }], guess: "certain", reason: "", problems })
const reply = (...entries: Proposal[]): UnpackReply => ({ entries, skipped: [] })

test("renaming rechecks a duplicate but cannot clear a loader error", () => {
  const drafts = draftsOf(reply(
    proposal("skill", "review", [{ kind: "invalid_entry", message: MISNAMED }]),
    proposal("command", "deploy", [{ kind: "duplicate", message: "dup" }]),
    proposal("command", "deploy", [{ kind: "duplicate", message: "dup" }]),
    proposal("skill", "huge", [{ kind: "too_large", message: TOO_LARGE }]),
  ))
  expect(Object.fromEntries(uploadProblems(drafts, [], null))).toEqual({ 0: MISNAMED, 2: NAME_IN_BATCH, 3: TOO_LARGE })
  const fixed: Draft[] = drafts.map((draft) => (draft.key === "0" ? { ...draft, name: "other" } : draft.key === "2" ? { ...draft, name: "ship" } : draft.key === "3" ? { ...draft, skip: true } : draft))
  expect(blockingProblems(fixed[0]!)).toEqual([MISNAMED])
  expect(Object.fromEntries(uploadProblems(fixed, [], null))).toEqual({ 0: MISNAMED })
})

test("a replacement authorizes only the reviewed target, entry and revision, and does not carry over to new files", () => {
  const [draft] = draftsOf(reply(proposal("command", "review")))
  const clash = existing("own:command:review", "commands", "review", true)
  const confirmed = { ...draft!, replace: { node: null, id: clash.id, revision: clash.revision } }
  expect(draftPlanned([confirmed], [clash], null)[0]?.replace).toBe(clash)
  expect(draftPlanned([confirmed], [clash], GPU)[0]?.replace).toBeNull()
  for (const changed of [{ ...clash, revision: "later" }, { ...clash, id: "lib_review" }]) {
    expect(uploadProblems([confirmed], [changed], null).get(confirmed.key)).toBe(NAME_IN_TARGET)
  }
  expect(uploadProblems(draftsOf(reply(proposal("command", "review"))), [clash], null).get(confirmed.key)).toBe(NAME_IN_TARGET)
  expect(draftFiles({ ...draft!, name: "renamed" })[0]?.content).toBe(SKILL_TEXT.replace("name: review", "name: renamed"))
})

test("an upload creates in the hub library to every node as chosen, replaces at the revision read, and writes a node's own entry", async () => {
  const calls: unknown[] = []
  const client = {
    hubCreate: async (...args: unknown[]) => { calls.push(["hubCreate", ...args]); return listed("lib_new") },
    hubReplace: async (...args: unknown[]) => { calls.push(["hubReplace", ...args]); return listed("lib_review") },
    create: async (...args: unknown[]) => { calls.push(["create", ...args]); return { name: "x", revision: "1" } },
    replace: async (...args: unknown[]) => { calls.push(["replace", ...args]); return { name: "x", revision: "2" } },
  } as unknown as LibraryClient
  const [draft] = draftsOf(reply(proposal("skill", "review")))
  const renamed = { ...draft!, name: "review-2" }
  const files = [{ path: "SKILL.md", content: SKILL_TEXT.replace("name: review", "name: review-2") }]
  expect(await saveOne(client, { kind: "hub" }, renamed, planned("0", "skills", "review-2"), false)).toEqual({ key: "0", outcome: "created", id: "lib_new" })
  expect(await saveOne(client, { kind: "hub" }, draft!, planned("0", "skills", "review", { replace: existing("lib_review", "skills", "review") }), true)).toEqual({ key: "0", outcome: "replaced", id: "lib_review" })
  expect(await saveOne(client, { kind: "node", node: GPU }, draft!, planned("0", "skills", "review"), true)).toEqual({ key: "0", outcome: "created" })
  expect(await saveOne(client, { kind: "node", node: GPU }, draft!, planned("0", "skills", "review", { replace: existing("review", "skills", "review") }), true)).toEqual({ key: "0", outcome: "replaced" })
  expect(calls).toEqual([
    ["hubCreate", "skill", "review-2", files, false],
    ["hubReplace", "lib_review", "rev-lib_review", [{ path: "SKILL.md", content: SKILL_TEXT }]],
    ["create", GPU, "skills", "review", [{ path: "SKILL.md", content: SKILL_TEXT }]],
    ["replace", GPU, "skills", "review", "rev-review", [{ path: "SKILL.md", content: SKILL_TEXT }]],
  ])
})

const entry = (id: string, name: string, revision: string): HubLibraryEntry => ({ ...listed(id), name, revision })

test("a bulk request names holders to assign, revisions to delete, and nothing more to switch", () => {
  const entries = [entry("lib_a", "a", "1"), entry("own:skill:b", "b", "rev-b")]
  expect(bulkRequest("assign", entries, [GPU])).toEqual({ action: "assign", ids: ["lib_a", "own:skill:b"], holders: [GPU] })
  expect(bulkRequest("delete", entries, [])).toEqual({ action: "delete", ids: ["lib_a", "own:skill:b"], revisions: { lib_a: "1", "own:skill:b": "rev-b" } })
  expect(bulkRequest("all_nodes_on", entries, [GPU])).toEqual({ action: "all_nodes_on", ids: ["lib_a", "own:skill:b"] })
})

test("bulk results read with the entry's name, plain words for the failure's kind, and the hub's own file deleted", () => {
  const rows = bulkRows({
    library_revision: "4",
    results: [
      { id: "own:skill:b", ok: true, withdrawn: [GPU], file_deleted: true },
      { id: "lib_a", ok: false, kind: "own_entry", error: "own" },
      { id: "lib_c", ok: false, kind: "node_refused", error: "A holder did not take the change", holders: [{ holder: NAS, outcome: "refused", code: "node_refused" }] },
    ],
  }, [entry("lib_a", "a", "1"), entry("own:skill:b", "b", "2")])
  expect(rows.map((row) => [row.name, row.ok, row.reason, row.fileDeleted, row.holders.length])).toEqual([
    ["b", true, undefined, true, 0],
    ["a", false, refusalWords("own_entry"), false, 0],
    ["lib_c", false, "A holder did not take the change", false, 1],
  ])
})

test("an assign after an import reads the library's revision, and once more when it moved in between", async () => {
  const revisions = ["5", "6"]
  const sent: [string, BulkRequest][] = []
  const client = {
    hub: async () => ({ revision: revisions.shift()!, entries: [] }),
    hubBulk: async (revision: string, request: BulkRequest) => {
      sent.push([revision, request])
      if (revision === "5") throw new Refused("stale", STALE_STATUS)
      return { library_revision: "7", results: [] }
    },
  } as unknown as LibraryClient
  await assignAfter(client, ["lib_a"], [GPU])
  expect(sent).toEqual([["5", { action: "assign", ids: ["lib_a"], holders: [GPU] }], ["6", { action: "assign", ids: ["lib_a"], holders: [GPU] }]])
})
