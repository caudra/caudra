import { expect, test } from "bun:test"

import type { Computer, ComputerSize, SizePlan } from "@/computers/api"
import {
  APPLY_NOW,
  DISK_ONLY_GROWS,
  GIB_NUMBER,
  LIVE_ONLY,
  RESTART_STOPS_ALL,
  SAVE,
  SAVE_FOR_NEXT_START,
  WHOLE_NUMBER,
  atMost,
  changedElsewhereText,
  diffLines,
  draftOf,
  grownDisk,
  interruptsLead,
  machineWarnings,
  memoryWarning,
  nextStartText,
  rebasedDraft,
  resizedText,
  rolledBackText,
  sizeActions,
  sizeEdit,
  stepped,
  yoursText,
} from "@/computers/size"

const BASE: ComputerSize = { cpus: 4, memory_mib: 8192, disk_gib: 64 }
const ODD_MEMORY: ComputerSize = { ...BASE, memory_mib: 1536 }
const LIMITS: ComputerSize = { cpus: 64, memory_mib: 256 * 1024, disk_gib: 4096 }
const MACHINE = "atlas"
const NAME = "dev"

function plan(effects: SizePlan["effects"], memoryInUse = 0): SizePlan {
  return {
    size: BASE,
    revision: 0,
    running: true,
    effects,
    conflicts: [],
    machine: { cpus: 8, memory_mib: 64 * 1024 },
    in_use: { cpus: 2, memory_mib: memoryInUse },
    limits: LIMITS,
    interrupts: { terminals: 0, desktop: false, session: null },
  }
}

function computer(size: ComputerSize, nextStart: ComputerSize | null = null): Computer {
  return {
    name: NAME, id: "cmp_dev", image: "dev-ubuntu", image_id: "dev-ubuntu", image_digest: null, state: "running", ...size, next_start: nextStart, revision: 1,
    network: "public", project: null, created_by: "user", created_ms: 0, used_ms: 0, capabilities: { desktop: false, a11y: false, user: null },
  }
}

test.each([
  ["nothing changed", draftOf(BASE), BASE, {}, {}],
  ["the CPUs changed", { ...draftOf(BASE), cpus: "8" }, BASE, { cpus: 8 }, {}],
  ["the memory changed in GiB", { ...draftOf(BASE), memory_mib: "1.5" }, BASE, { memory_mib: 1536 }, {}],
  ["a memory size that is no whole GiB stayed", draftOf(ODD_MEMORY), ODD_MEMORY, {}, {}],
  ["the same value was typed another way", { ...draftOf(BASE), cpus: "4.0" }, BASE, {}, {}],
  ["the disk shrank", { ...draftOf(BASE), disk_gib: "32" }, BASE, {}, { disk_gib: DISK_ONLY_GROWS }],
  ["the CPUs passed the limit", { ...draftOf(BASE), cpus: "65" }, BASE, {}, { cpus: atMost("cpus", LIMITS.cpus) }],
  ["the CPUs are no whole number", { ...draftOf(BASE), cpus: "2.5" }, BASE, {}, { cpus: WHOLE_NUMBER }],
  ["the memory is empty", { ...draftOf(BASE), memory_mib: "" }, BASE, {}, { memory_mib: GIB_NUMBER }],
])("an edit where %s", (_, draft, base, change, problems) => {
  expect(sizeEdit(draft, base, LIMITS)).toEqual({ change, problems })
})

test.each([
  ["cpus", 1, BASE, "5"],
  ["cpus", -10, BASE, "1"],
  ["memory_mib", 1, ODD_MEMORY, "2"],
  ["memory_mib", -1, ODD_MEMORY, "1"],
  ["disk_gib", -1, BASE, "64"],
  ["disk_gib", 1, BASE, "65"],
] as const)("stepping %s by %d", (field, steps, base, expected) => {
  expect(stepped(draftOf(base), field, steps, base)[field]).toBe(expected)
})

test.each([
  [false, "80"],
  [true, "128"],
])("the disk chips grow it, doubling it: %p", (double, expected) => {
  expect(grownDisk(draftOf(BASE), BASE, double).disk_gib).toBe(expected)
})

test("the diff lists only the changes, with when each takes effect once planned", () => {
  const change = { cpus: 8, disk_gib: 128 }
  const planned = plan([
    { field: "cpus", effect: "after_restart" },
    { field: "disk_gib", effect: "now" },
  ])

  expect(diffLines(BASE, change, null)).toEqual(["CPUs 4 → 8", "Disk 64 GiB → 128 GiB"])
  expect(diffLines(BASE, change, planned)).toEqual(["CPUs 4 → 8 · after a restart", "Disk 64 GiB → 128 GiB · now"])
})

test.each([
  ["stopped", false, null, SAVE, "now", false],
  ["running, all of it live", true, plan([{ field: "cpus", effect: "now" }]), APPLY_NOW, "now", false],
  ["running, some after a restart", true, plan([{ field: "cpus", effect: "now" }, { field: "memory_mib", effect: "after_restart" }]), SAVE_FOR_NEXT_START, "next_start", true],
  ["running, before the plan", true, null, SAVE_FOR_NEXT_START, "next_start", true],
] as const)("the safest action comes first: %s", (_, running, planned, label, policy, restart) => {
  expect(sizeActions(running, planned)).toEqual({ primary: { label, policy }, restart })
})

test("a running linked computer never restarts for a size, and a preview takes only what it can change live", () => {
  const restarting = plan([{ field: "memory_mib", effect: "after_restart" }])
  expect(sizeActions(true, restarting, "linked")).toEqual({ primary: { label: SAVE_FOR_NEXT_START, policy: "next_start" }, restart: false })
  expect(sizeActions(true, restarting, "disposable")).toEqual({ primary: { label: APPLY_NOW, policy: "now" }, restart: false, unavailable: LIVE_ONLY })
  expect(sizeActions(true, plan([{ field: "cpus", effect: "now" }]), "disposable")).toEqual({ primary: { label: APPLY_NOW, policy: "now" }, restart: false })
})

test.each([
  [{ terminals: 0, desktop: false, session: null }, RESTART_STOPS_ALL],
  [{ terminals: 1, desktop: false, session: null }, "Restarting stops 1 terminal."],
  [{ terminals: 2, desktop: true, session: { id: "s1", title: "Fix CI" } }, "Restarting stops 2 terminals, the desktop and the agent in"],
  [{ terminals: 0, desktop: true, session: null }, "Restarting stops the desktop."],
])("a restart names what it interrupts: %#", (interrupts, expected) => {
  expect(interruptsLead(interrupts)).toBe(expected)
})

test.each([
  ["restart", true, { ...BASE, cpus: 8 }, null, "Restarted dev with 8 CPUs."],
  ["next_start", true, BASE, { ...BASE, cpus: 8 }, "dev gets 8 CPUs at its next start."],
  ["now", false, { ...BASE, cpus: 8, memory_mib: 16384 }, null, "dev now has 8 CPUs and 16 GiB of memory."],
] as const)("a change that went through as %s says what it did", (policy, wasRunning, size, nextStart, expected) => {
  const change = size.memory_mib === BASE.memory_mib ? { cpus: 8 } : { cpus: 8, memory_mib: 16384 }
  expect(resizedText(computer(size, nextStart), change, policy, wasRunning)).toBe(expected)
})

test.each([
  [false, "Couldn't start with the new size, so it restarted with the old one (4 CPUs, 8 GiB)."],
  [true, "Couldn't start with the new size, so it restarted with the old one (4 CPUs, 8 GiB). The disk stays at 64 GiB."],
])("a rolled-back restart names the old size, and the disk when it grew: %p", (diskGrown, expected) => {
  expect(rolledBackText(BASE, diskGrown)).toBe(expected)
})

test.each([
  [null, null],
  [BASE, null],
  [{ ...BASE, cpus: 8 }, "Next start: 8 CPUs"],
  [{ ...BASE, cpus: 8, memory_mib: 16384 }, "Next start: 8 CPUs, 16 GiB"],
])("a size saved for the next start is pending until then: %#", (nextStart, expected) => {
  expect(nextStartText(computer(BASE, nextStart))).toBe(expected)
})

test.each([
  ["fits", 0, BASE, []],
  ["asks more memory than is left", 40 * 1024, { ...BASE, memory_mib: 32 * 1024 }, ["atlas has 64 GiB. Other running computers already use 40 GiB."]],
  ["asks more CPUs than it has", 0, { ...BASE, cpus: 8 }, ["atlas has 8 CPUs. Other running computers already use 2."]],
] as const)("the machine warns when a size %s", (_, memoryInUse, wanted, expected) => {
  expect(machineWarnings(MACHINE, plan([], memoryInUse), wanted)).toEqual([...expected])
})

test.each([
  ["less than recommended", 2048, 1024, "Browsers and other large apps may crash with less than 2 GiB of memory."],
  ["less than a recommendation in MiB", 1536, 1024, "Browsers and other large apps may crash with less than 1536 MiB of memory."],
  ["exactly as recommended", 2048, 2048, null],
  ["more than recommended", 2048, 4096, null],
  ["with no recommendation", undefined, 256, null],
  ["with no memory asked", 2048, undefined, null],
  ["with memory that is no number", 2048, null, null],
] as const)("memory %s warns only when too little", (_, recommended, memory, expected) => {
  expect(memoryWarning(recommended, memory)).toBe(expected)
})

test("a change made elsewhere shows theirs and yours", () => {
  expect(changedElsewhereText(BASE, { ...BASE, cpus: 8 })).toBe("Changed on another device: CPUs 8")
  expect(yoursText(BASE, { cpus: 12 })).toBe("Yours: CPUs 12")
})

test("a review keeps the fields the person edited and takes the others from the other device", () => {
  const from: ComputerSize = { cpus: 2, memory_mib: 4096, disk_gib: 16 }
  const theirs: ComputerSize = { cpus: 8, memory_mib: 8192, disk_gib: 16 }
  const draft = { ...draftOf(from), disk_gib: "32" }

  expect(rebasedDraft(draft, from, theirs)).toEqual({ ...draftOf(theirs), disk_gib: "32" })
})
