import { expect, test } from "bun:test"

import type { TargetRow } from "@/bulk/apply"
import { NODES_AT_ONCE } from "@/provider-accounts/fleet"
import { rowsOf, withSelf } from "@/headless/use-hub-assignments"
import { entriesByKind } from "@/headless/use-hub-library"
import { checkTarget, copyTo, copyToEach, type CopyResult } from "@/headless/use-library-copy"
import { hubSource, nodeSource, sentFiles } from "@/headless/use-library-editor"
import { entryMatches, libraryRefusal } from "@/headless/use-node-library"
import type { AssignmentsReply } from "@/hub-provider-accounts/api"
import { libraryClient, LIBRARY_WRITE_OPERATION, type LibraryClient, type LibraryReply, type SentFile } from "@/library/api"
import { COPY_STOPPED, INVALID_ENTRY_NAME, INVALID_PATH, INVALID_PROFILE_NAME, nameProblem, NO_LIBRARY_WRITE, PATH_TAKEN, renamedFrontmatter, STALE_ENTRY } from "@/library/text"
import { Refused } from "@/lib/api"
import { SELF_NODE } from "@/lib/node"
import type { SettingsClient } from "@/settings/api"
import { testNodeId } from "@/test/ids"

const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const SKILL = "---\nname: new-skill\ndescription: d\n---\nbody\n"
const OFFLINE = "offline words"
const NODE_SAID = "The profile does not load: unknown layout"

test.each([
  ["skills", "review", null],
  ["skills", "", "Enter a name."],
  ["skills", ".hidden", INVALID_ENTRY_NAME],
  ["commands", "git/commit", INVALID_ENTRY_NAME],
  ["commands", "hub:x", INVALID_ENTRY_NAME],
  ["commands", "ends.", INVALID_ENTRY_NAME],
  ["profiles", "terse_1", null],
  ["profiles", "builtin", INVALID_PROFILE_NAME],
  ["profiles", "has space", INVALID_PROFILE_NAME],
] as const)("a %s name %p reads %p", (kind, name, problem) => {
  expect(nameProblem(kind, name)).toBe(problem)
})

test.each([
  ["scripts/run.sh", [], null],
  ["../out", [], INVALID_PATH],
  ["a//b", [], INVALID_PATH],
  ["SKILL.md", ["SKILL.md"], PATH_TAKEN],
  ["scripts", ["scripts/run.sh"], PATH_TAKEN],
  ["scripts/run.sh/x", ["scripts/run.sh"], PATH_TAKEN],
] as const)("a skill file path %p beside %p reads %p", async (path, others, problem) => {
  const { pathProblem } = await import("@/library/text")
  expect(pathProblem(path, others)).toBe(problem)
})

test("a skill's frontmatter name follows a rename only while it still names the entry", () => {
  expect(renamedFrontmatter(SKILL, "new-skill", "review")).toBe(SKILL.replace("new-skill", "review"))
  expect(renamedFrontmatter(SKILL, "other", "review")).toBe(SKILL)
  expect(renamedFrontmatter("---\ndescription: d\n---\nname: new-skill\n", "new-skill", "review")).toBe("---\ndescription: d\n---\nname: new-skill\n")
})

test("a save sends binary files in base64 and marks executables, renaming only a skill's SKILL.md frontmatter", () => {
  const files = [
    { path: "SKILL.md", content: SKILL, binary: false, executable: false },
    { path: "run.sh", content: "echo new-skill", binary: false, executable: true },
    { path: "logo.png", content: "iVBORw0=", binary: true, executable: false },
  ]
  expect(sentFiles("skills", files, "new-skill", "review")).toEqual([
    { path: "SKILL.md", content: SKILL.replace("new-skill", "review") },
    { path: "run.sh", content: "echo new-skill", executable: true },
    { path: "logo.png", content: "iVBORw0=", binary: true },
  ])
})

test("a search matches every word in an entry's name or description", () => {
  expect(entryMatches({ name: "review", description: "Reads a diff" }, "diff rev")).toBe(true)
  expect(entryMatches({ name: "review", description: null }, "diff")).toBe(false)
})

test("a named command follows its rename, preserving CRLF, trailing whitespace and names outside the frontmatter", () => {
  const content = "---\r\nname: 'old'  \r\n---\r\nname: old\r\n"
  const files = [{ path: "old.md", content, binary: false, executable: false }]
  expect(sentFiles("commands", files, "old", "new")[0]?.content).toBe(content.replace("'old'", "new"))
  expect(sentFiles("commands", files, "old", "old")[0]?.content).toBe(content)
  expect(sentFiles("profiles", files, "old", "new")[0]?.content).toBe(content)
})

test("a new library copy explicitly goes to all nodes, but writing the hub's personal file never sets all_nodes", async () => {
  const bodies: unknown[] = []
  const entry = { id: "own:skill:review", name: "review", revision: "1", source: "own", kind: "skill", all_nodes: false, holders: [] }
  const client = libraryClient(async (_, init) => {
    bodies.push(JSON.parse(String(init?.body)))
    return Response.json(entry)
  }, { getItem: () => "token", setItem: () => {}, removeItem: () => {} })
  await hubSource(client, "skills", null).save("review", null, FILES)
  await hubSource(client, "skills", entry).save("review", entry.revision, FILES)
  await nodeSource(client, SELF_NODE, "skills", null).save("review", null, FILES)
  expect(bodies).toEqual([{ name: "review", kind: "skill", files: FILES, all_nodes: true }, { files: FILES }, { files: FILES }])
})

test("a refusal reads as the stale words, plainer words for its kind, or what the node said", () => {
  expect(libraryRefusal(new Refused("stale", 412), STALE_ENTRY)).toBe(STALE_ENTRY)
  expect(libraryRefusal(new Refused("taken", 409, { error: "taken", kind: "exists" }))).toBe("An entry of this name already exists.")
  expect(libraryRefusal(new Refused(NODE_SAID, 422, { error: NODE_SAID, kind: "invalid_profile" }))).toBe(NODE_SAID)
})

test("the hub library's entries group by kind, by name", () => {
  const entry = (id: string, kind: "skill" | "command", name: string) => ({ id, kind, name, revision: "r", source: "library" as const, all_nodes: false, holders: [] })
  const groups = entriesByKind({ revision: "1", entries: [entry("b", "skill", "zeta"), entry("a", "skill", "alpha"), entry("c", "command", "deploy")] })
  expect([groups.skills.map((listed) => listed.name), groups.profiles, groups.commands.map((listed) => listed.name)]).toEqual([["alpha", "zeta"], [], ["deploy"]])
})

test("a node holds a library entry by id, and the hub rides in the change as self", () => {
  const reply: AssignmentsReply = {
    revision: "3",
    nodes: [{ node: GPU, label: "gpu", managed: true, provider_accounts: [], endpoints: [], library: ["lib_1"] }, { node: NAS, label: "nas", managed: true, provider_accounts: [], endpoints: [] }],
    hub_library: [],
  }
  const resource = { kind: "skill", id: "lib_1" } as const
  expect(rowsOf(reply, resource, () => true).map((row) => [row.label, row.holds])).toEqual([["gpu", true], ["nas", false]])
  const own = { resource, add: [{ node: NAS }], remove: [] }
  expect(withSelf([own], true)).toEqual([{ resource, add: [{ node: NAS }, { node: SELF_NODE }], remove: [] }])
  expect(withSelf([own], false)).toEqual([{ resource, add: [{ node: NAS }], remove: [{ node: SELF_NODE }] }])
  expect(withSelf([own], null)).toEqual([own])
})

const listing = (own: string[], skillsExist = true): LibraryReply => {
  const empty = { own: [], hub: [], builtin: [] }
  const directory = { path: "/c/skills", exists: skillsExist, compatibility: false }
  return {
    skills: { ...empty, own: own.map((name) => ({ scope: "user" as const, name, revision: `rev-${name}`, files: [] })) },
    profiles: empty,
    commands: empty,
    directories: { skills: directory, profiles: directory, commands: directory },
  }
}

interface Written { node: string; name: string; revision: string | null }

function fakeClient(replies: Record<string, LibraryReply | Error>, refuse?: Error) {
  const written: Written[] = []
  const client = {
    read: async (node: string) => {
      const reply = replies[node]
      if (reply instanceof Error) throw reply
      return reply!
    },
    create: async (node: string, _kind: string, name: string) => {
      if (refuse) throw refuse
      written.push({ node, name, revision: null })
      return { name, revision: "new" }
    },
    replace: async (node: string, _kind: string, name: string, revision: string) => {
      written.push({ node, name, revision })
      return { name, revision: "next" }
    },
  } as unknown as LibraryClient
  return { client, written }
}

const settings = (operations: Record<string, string[]>) => ({ operations: async (node: string) => operations[node] ?? [] }) as unknown as SettingsClient
const row = (id: string, skip: string | null = null): TargetRow => ({ id: testNodeId(id), label: id, online: skip === null, skip })
const FILES: SentFile[] = [{ path: "SKILL.md", content: SKILL }]

test("a copy's review finds each node's own entry of the name, and skips a node offline or unable to write", async () => {
  const { client } = fakeClient({ [testNodeId("gpu")]: listing(["review"]), [testNodeId("nas")]: listing([], false) })
  const can = settings({ [testNodeId("gpu")]: [LIBRARY_WRITE_OPERATION], [testNodeId("nas")]: [LIBRARY_WRITE_OPERATION] })
  expect(await checkTarget(client, can, row("gpu"), "skills", "review")).toEqual({ state: "ready", existing: "rev-review", startsFolder: false })
  expect(await checkTarget(client, can, row("nas"), "skills", "review")).toEqual({ state: "ready", existing: null, startsFolder: true })
  expect(await checkTarget(client, can, row("old"), "skills", "review")).toEqual({ state: "skipped", reason: NO_LIBRARY_WRITE })
  expect(await checkTarget(client, can, row("box", OFFLINE), "skills", "review")).toEqual({ state: "skipped", reason: OFFLINE })
})

test("a copy replaces at the revision the review read, creates where none was, and says why one failed", async () => {
  const { client, written } = fakeClient({})
  expect(await copyTo(client, row("gpu"), { state: "ready", existing: "rev-review", startsFolder: false }, "skills", "review", FILES)).toMatchObject({ outcome: "replaced" })
  expect(await copyTo(client, row("nas"), { state: "ready", existing: null, startsFolder: false }, "skills", "review", FILES)).toMatchObject({ outcome: "created" })
  expect(await copyTo(client, row("box"), { state: "skipped", reason: OFFLINE }, "skills", "review", FILES)).toMatchObject({ outcome: "skipped", reason: OFFLINE })
  expect(written).toEqual([{ node: testNodeId("gpu"), name: "review", revision: "rev-review" }, { node: testNodeId("nas"), name: "review", revision: null }])
  const taken = fakeClient({}, new Refused("taken", 409, { error: "taken", kind: "exists" }))
  expect(await copyTo(taken.client, row("gpu"), { state: "ready", existing: null, startsFolder: false }, "skills", "review", FILES)).toMatchObject({ outcome: "failed", reason: "An entry of this name already exists." })
})

test("a copy to many nodes settles each as it lands, and once stopped settles every node it never started as skipped", async () => {
  const held = new Map<string, () => void>()
  const client = {
    create: (node: string, _kind: string, name: string) => new Promise((resolve) => held.set(node, () => resolve({ name, revision: "new" }))),
  } as unknown as LibraryClient
  const targets = Array.from({ length: NODES_AT_ONCE + 1 }, (_, index) => row(`node-${index}`))
  const checks = new Map(targets.map((target) => [target.id, { state: "ready", existing: null, startsFolder: false } as const]))
  const settled: CopyResult[] = []
  let landed = () => {}
  const lands = () => new Promise<void>((resolve) => { landed = resolve })
  const stop = new AbortController()
  const done = copyToEach(client, targets, checks, "skills", "review", FILES, { signal: stop.signal, settle: (result) => { settled.push(result); landed() } })
  expect([...held.keys()]).toEqual(targets.slice(0, NODES_AT_ONCE).map((target) => target.id))

  let next = lands()
  held.get(targets[1]!.id)!()
  await next
  expect(settled.map((result) => [result.label, result.outcome])).toEqual([["node-1", "created"]])

  stop.abort()
  next = lands()
  held.get(targets[0]!.id)!()
  await next
  expect(held.size).toBe(NODES_AT_ONCE)
  for (const target of targets.slice(2, NODES_AT_ONCE)) held.get(target.id)!()
  await done
  expect(settled.map((result) => [result.label, result.outcome, result.reason])).toEqual([
    ["node-1", "created", undefined],
    ["node-0", "created", undefined],
    ["node-2", "created", undefined],
    ["node-3", "created", undefined],
    ["node-4", "skipped", COPY_STOPPED],
  ])
})
