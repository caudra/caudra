import { expect, test } from "bun:test"

import { LINKED, linkedNode, listing } from "@/chat/machine/fixtures"
import {
  dialogTitle, fenced, itemNotes, jobPill, KEEPS_FIREWALL, markText, mirrorHome, mirrorNotes, mirrorPill, NAME_RULES, nameProblem, outcomeText, progressTitle, RELAYED, renames, spaceText,
  startLabel, transferMark, unusable, type MirrorPlan, type PlannedComputer, type TransferItem, type TransferJob, type TransferPlan,
} from "@/computers/transfers"
import { SELF_NODE, shortNodeId, type NodeId } from "@/lib/node"
import { machineName } from "@/store"
import { testNodeId } from "@/test/ids"

const WEB = "nod_web2" as NodeId
const GIB = 1024 ** 3
const MIB = 1024 ** 2
const NOT_ALLOWED = "web-2 does not let this hub manage its computers"

function planned(name: string, change: Partial<PlannedComputer> = {}): PlannedComputer {
  return {
    node: SELF_NODE, id: `cmp_${name}`, name, kind: "independent", running: false, size_bytes: GIB, target_firewall: { source: { kind: "own" }, destination: {}, reason: null },
    proposed_name: name, route: "direct", stops: false, restarts: false, ...change,
  }
}

function mirror(name: string, change: Partial<MirrorPlan> = {}): MirrorPlan {
  return { home: SELF_NODE, template: `tpl_${name}`, name, versions: [1, 2], size_bytes: 2 * GIB, existing: false, explicit: false, ...change }
}

function plan(change: Partial<TransferPlan> = {}): TransferPlan {
  return { to: WEB, mode: "move", items: [], mirrors: [], skipped: [], target: { arch: "x86_64", send_bytes: 1.5 * GIB, needed_bytes: 3 * GIB, free_bytes: 120 * GIB }, ...change }
}

type Holdable = Parameters<typeof transferMark>[2]

function lifecycle(change: Partial<NonNullable<Holdable["lifecycle"]>>): Holdable["lifecycle"] {
  return { kind: "independent", template: null, pinned: null, system: null, boot: 1, revision: 1, pending: null, deadline_ms: null, ...change }
}

function row(name: string, change: Partial<TransferItem> = {}): TransferItem {
  return { node: SELF_NODE, id: `cmp_${name}`, name, proposed_name: name, dependency: false, phase: "preparing", result: null, ...change }
}

function job(items: TransferItem[], change: Partial<TransferJob> = {}): TransferJob {
  return { job: "xfr_1", to: WEB, mode: "move", items, done: false, recovering: null, seq: 1, ...change }
}

test.each([
  [plan({ items: [planned("a"), planned("b"), planned("c")] }), "Move 3 computers to web-2"],
  [plan({ mode: "copy", items: [planned("a")], mirrors: [mirror("base", { explicit: true }), mirror("dep")] }), "Copy 1 computer and 1 template to web-2"],
  [plan({ mode: "copy", mirrors: [mirror("base", { explicit: true })] }), "Copy 1 template to web-2"],
  [plan({ mode: "copy", items: [planned("a"), planned("base", { template_mode: "fork" })], mirrors: [mirror("web", { explicit: true })] }), "Copy 1 computer and 2 templates to web-2"],
  [plan(), "Move nothing"],
])("the review's button names what goes and where: %#", (reviewed, label) => {
  expect(startLabel(reviewed, "web-2")).toBe(label)
})

test("the dialog names the machine once chosen", () => {
  expect(dialogTitle("copy", null)).toBe("Copy to another machine")
  expect(dialogTitle("move", "web-2")).toBe("Move to web-2")
})

test.each([
  [planned("a"), "move", [KEEPS_FIREWALL]],
  [planned("a", { stops: true }), "move", ["Stops, then starts again on web-2.", KEEPS_FIREWALL]],
  [planned("a", { stops: true }), "copy", ["Stops while it's copied.", KEEPS_FIREWALL]],
  [planned("a", { stops: true, restarts: true }), "copy", ["Stops while it's copied, then runs again here and on web-2.", KEEPS_FIREWALL]],
  [planned("a", { route: "relayed", target_firewall: { source: { kind: "profile", name: "dev" }, destination: {}, reason: "web-2 doesn't have hub profile dev, so the computer gets the same rules as its own." } }), "move", ["web-2 doesn't have hub profile dev, so the computer gets the same rules as its own.", RELAYED]],
  [planned("a", { target_firewall: { source: { kind: "profile", name: "dev" }, destination: { hub_profile: { profile: "fwp_dev" } }, reason: null } }), "move", ["Follows hub profile dev on web-2."]],
] as const)("a computer's notes say what it goes through: %#", (item, mode, notes) => {
  expect(itemNotes(item, mode, "web-2")).toEqual([...notes])
})

test("a mirror says the versions it gets and their size, or that it needs none", () => {
  expect(mirrorNotes(mirror("base"))).toBe("v1, v2 · 2 GB")
  expect(mirrorNotes(mirror("base", { existing: true, versions: [3], size_bytes: 512 * MIB }))).toBe("Adds v3 · 512 MB")
  expect(mirrorNotes(mirror("base", { existing: true, versions: [] }))).toBe("Already up to date")
})

test("space names what the transfer needs and what the machine has", () => {
  expect(spaceText(plan(), "web-2")).toBe("Sends about 1.5 GB and needs up to 3 GB. web-2 has 120 GB free.")
})

test("a machine that can take nothing says why, from the first skip", () => {
  expect(unusable(plan({ skipped: [{ node: SELF_NODE, id: "cmp_a", name: "a", reason: "web-2 runs arm64" }] }))).toBe("web-2 runs arm64")
  expect(unusable(plan({ mirrors: [mirror("dep")] }))).toBe("Nothing to send")
  expect(unusable(plan({ items: [planned("a")] }))).toBeNull()
})

test.each([
  ["dev-2", null],
  ["2dev", NAME_RULES],
  ["dev-", NAME_RULES],
  ["Dev", NAME_RULES],
  ["runtime", NAME_RULES],
  ["a".repeat(63), null],
  ["a".repeat(64), NAME_RULES],
])("a typed name %p is checked as the machine checks it", (name, problem) => {
  expect(nameProblem(name)).toBe(problem)
})

test("only names changed from the proposal are sent, for computers and new mirrors", () => {
  const reviewed = plan({ items: [planned("a", { proposed_name: "a-2" }), planned("b")], mirrors: [mirror("base"), mirror("held", { existing: true })] })
  const typed = { cmp_a: "a-new", cmp_b: "b", tpl_base: "base-web", tpl_held: "renamed", cmp_gone: "x" }
  expect(renames(reviewed, typed)).toEqual({ cmp_a: "a-new", tpl_base: "base-web" })
})

test("the pill counts the computers, leaves out mirrors and skips, and shows the rate of the row sending", () => {
  const running = job([
    row("base", { dependency: true, result: { status: "copied", id: "tpl_base" } }),
    row("a", { result: { status: "moved", id: "cmp_a" } }),
    row("b", { phase: "sending", bytes: MIB, total: GIB, rate: 410 * MIB }),
    row("c"),
    row("d", { result: { status: "skipped", reason: "gone" } }),
  ])
  expect(jobPill(running)).toBe("Moving 2 of 3 · 410 MB/s")
  expect(progressTitle(running, "web-2")).toBe("Moving 3 items to web-2")
})

test("a finished job says how many failed", () => {
  const items = [row("a", { result: { status: "moved", id: "cmp_a" } }), row("b", { result: { status: "failed", error: "disk full" } })]
  expect(jobPill(job(items, { done: true }))).toBe("Move finished, 1 failed")
  expect(jobPill(job(items.slice(0, 1), { done: true, mode: "copy" }))).toBe("Copy finished")
  expect(progressTitle(job(items, { done: true }), "web-2")).toBe("Move to web-2")
})

test("a mirror installed during a move reads as installed, and a failure carries its error", () => {
  expect(outcomeText({ status: "copied", id: "tpl_a" }, "move").label).toBe("Installed")
  expect(outcomeText({ status: "copied", id: "cmp_a" }, "copy").label).toBe("Copied")
  expect(outcomeText({ status: "failed", error: "disk full" }, "move")).toEqual({ label: "Failed", tone: "error", detail: "disk full" })
})

test("a computer is held while it is sent or arriving, and by the fence its machine lists once the job is gone", () => {
  const computer = { id: "cmp_a", name: "a", lifecycle: null }
  expect(transferMark(job([row("a")]), SELF_NODE, computer)).toBeNull()
  expect(transferMark(job([row("a", { phase: "stopping" })]), SELF_NODE, computer)).toEqual({ kind: "outgoing", mode: "move", to: WEB })
  const arriving: Holdable = { id: "cmp_new", name: "a-2", lifecycle: lifecycle({ pending: "import" }) }
  expect(transferMark(job([row("a", { proposed_name: "a-2", phase: "sending" })]), WEB, arriving)).toEqual({ kind: "incoming", from: SELF_NODE })
  const held: Holdable = { ...computer, lifecycle: lifecycle({ transferring_to: WEB }) }
  expect(transferMark(null, SELF_NODE, held)).toEqual({ kind: "outgoing", mode: null, to: WEB })
  expect(fenced(held)).toBe(true)
  expect(fenced(computer)).toBe(false)
})

test("a card names the machine a transfer goes to or comes from", () => {
  const name = (node: string) => (node === WEB ? "web-2" : "hub")
  expect(markText({ kind: "outgoing", mode: "move", to: WEB }, name).label).toBe("Moving to web-2…")
  expect(markText({ kind: "incoming", from: SELF_NODE }, name).label).toBe("Arriving from hub…")
  expect(markText({ kind: "outgoing", mode: null, to: WEB }, name).label).toBe("Held for web-2")
})

test.each([
  [{ status: "synced", synced: 3, stopping: false }, "Synced v3", "ok"],
  [{ status: "syncing", synced: 2, stopping: false }, "Syncing", "busy"],
  [{ status: "offline", synced: 2, stopping: false }, "Offline", "warn"],
  [{ status: { failed: { error: NOT_ALLOWED } }, synced: null, stopping: false }, "Not allowed", "warn"],
  [{ status: { failed: { error: "disk full" } }, synced: null, stopping: false }, "Failed", "error"],
  [{ status: "synced", synced: 3, stopping: true }, "Stopping", "muted"],
] as const)("a mirror's pill reads %#", (mirrorState, label, tone) => {
  const pill = mirrorPill(mirrorState as Parameters<typeof mirrorPill>[0])
  expect([pill.label, pill.tone]).toEqual([label, tone])
})

const HUB = "studio"
const RECORDED = "old-name"
const UNLISTED = testNodeId("gone")
const MACHINES = { nodeListing: listing(linkedNode()), info: { version: "0.3.0", pid: 1, started_at: "2026-11-24T00:00:00Z", ephemeral: false, host: HUB } }
const named = (node: string, recorded?: string) => machineName(MACHINES, node, recorded)

test.each<[string, NodeId, string, string | undefined, string]>([
  ["the hub by its name now, on the hub", LINKED, SELF_NODE, RECORDED, HUB],
  ["a linked machine by its label now", SELF_NODE, LINKED, RECORDED, linkedNode().label],
  ["a machine the hub no longer lists by its recorded label", SELF_NODE, UNLISTED, RECORDED, RECORDED],
  ["a home another hub named by its recorded label, on the machine that keeps it", SELF_NODE, SELF_NODE, RECORDED, RECORDED],
  ["an unlisted machine from an older node by the start of its id", SELF_NODE, UNLISTED, undefined, shortNodeId(UNLISTED)],
])("a mirror names %s", (_, holder, home_node, home_label, expected) => {
  expect(mirrorHome(holder, { home_node, home_label }, named)).toBe(expected)
})
