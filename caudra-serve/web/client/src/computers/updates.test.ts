import { expect, test } from "bun:test"

import {
  appendLog, EMPTY_LOG, isUpdating, jobBanner, MAX_LOG_CHARS, planStarts, planSummary, restartable, restartTargets, resultText, runningJob, RUNNING_DRAFT_NOTE, STOPPED_NOTE, targetNotes, type UpdateFollower, type UpdateItem, type UpdateJob,
  type UpdateResult, type UpdateTarget, UPDATE_PROTOCOL,
} from "@/computers/updates"

function target(name: string, change: Partial<UpdateTarget> = {}): UpdateTarget {
  return { id: `cmp_${name}`, name, template: false, running: true, linked: [], ...change }
}

function item(of: UpdateTarget, result: UpdateResult | null, followers: UpdateFollower[] = []): UpdateItem {
  return { target: of, progress: null, result, restarted: [], followers }
}

function job(id: number, finished: boolean, items: UpdateItem[]): UpdateJob {
  return { protocol: UPDATE_PROTOCOL, job: id, finished, logs: true, items, skipped: [], nodes: [] }
}

const FOLLOWERS: UpdateFollower[] = [
  { id: "cmp_a", name: "a", boot: 3, running: true },
  { id: "cmp_b", name: "b", boot: 1, running: false },
  { id: "cmp_c", name: "c", boot: 7, running: true },
]

test.each([
  [{ targets: [target("dev")], skipped: [], nodes: [] }, "Updates 1 computer."],
  [{ targets: [target("web", { template: true })], skipped: [], nodes: [] }, "Updates 1 computer, a template."],
  [{ targets: [target("dev"), target("web", { template: true })], skipped: [{ name: "tmp", reason: "temporary" }], nodes: [] }, "Updates 2 computers, 1 of them a template. Skips 1."],
  [{ targets: [target("web", { template: true }), target("api", { template: true })], skipped: [], nodes: [] }, "Updates 2 computers, 2 of them templates."],
  [{ targets: [], skipped: [{ name: "tmp", reason: "temporary" }], nodes: [] }, "Updates nothing. Skips 1."],
])("a plan reads as one line", (plan, summary) => {
  expect(planSummary(plan)).toBe(summary)
})

test.each([
  ["ready", true, "Updates no system packages."],
  ["repair", true, "Updates no system packages."],
  ["current", false, "Updates nothing."],
  ["missing", false, "Updates nothing."],
  ["other_hub", false, "Updates nothing."],
] as const)("a plan whose only computer has a %p build of Caudra starts: %p", (build, starts, summary) => {
  const plan = { targets: [], skipped: [], nodes: [{ id: "cmp_dev", name: "dev", running: true, build }] }
  expect(planStarts(plan)).toBe(starts)
  expect(planSummary(plan)).toBe(summary)
})

test("a job counts Caudra in a computer apart from its packages", () => {
  const dev = target("dev")
  const node = { id: dev.id, name: dev.name, running: true, build: "ready" as const }
  const item = { target: dev, progress: null, result: { result: "updated" as const }, restarted: [], followers: [] }
  const running = { ...job(1, false, [item]), nodes: [{ target: node, result: null }] }
  expect(jobBanner(running)).toBe("Updating 1 computer, 1 of 2 done.")
  expect(jobBanner({ ...running, finished: true, nodes: [{ target: node, result: { result: "restarted" } }] })).toBe("Update finished: 1 updated, Caudra updated in 1 computer.")
  expect(jobBanner({ ...running, finished: true, nodes: [{ target: node, result: { result: "failed", error: "gone" } }] })).toBe("Update finished: 1 updated, Caudra not updated in 1 computer.")
})

test("a plan says what a template publishes, who is linked, and what happens to a stopped computer or a running draft", () => {
  expect(targetNotes(target("web", { template: true, running: false, linked: ["a", "b"] }))).toEqual(["Publishes a new version. Linked: a, b", STOPPED_NOTE])
  expect(targetNotes(target("web", { template: true }))).toEqual(["Publishes a new version.", RUNNING_DRAFT_NOTE])
  expect(targetNotes(target("dev", { running: false }))).toEqual([STOPPED_NOTE])
  expect(targetNotes(target("dev"))).toEqual([])
})

test.each([
  [{ result: "updated" }, "Updated", "ok", null],
  [{ result: "up_to_date" }, "Up to date", "muted", null],
  [{ result: "published", version: 4 }, "Published v4", "ok", null],
  [{ result: "skipped", reason: "no package manager" }, "Skipped", "muted", "no package manager"],
  [{ result: "failed", error: "apt failed" }, "Failed", "error", "apt failed"],
  [{ result: "cancelled" }, "Cancelled", "muted", null],
] as const)("a %p result reads as its label, tone and detail", (result, label, tone, detail) => {
  expect(resultText(result)).toEqual({ label, tone, detail })
})

test("an unpublished draft reads as a warning that says why", () => {
  const text = resultText({ result: "unpublished" })
  expect(text.tone).toBe("warn")
  expect(text.detail).not.toBeNull()
})

test("only running followers that were chosen restart, each at the boot the page saw, and none until chosen", () => {
  expect(restartTargets(FOLLOWERS, new Set())).toEqual([])
  expect(restartTargets(FOLLOWERS, new Set(["cmp_a", "cmp_b"]))).toEqual([{ id: "cmp_a", boot: 3 }])
  expect(restartTargets(FOLLOWERS, new Set(FOLLOWERS.map((follower) => follower.id)))).toEqual([{ id: "cmp_a", boot: 3 }, { id: "cmp_c", boot: 7 }])
})

test("followers offer a restart only once the job ended and only for templates it published", () => {
  const published = item(target("web", { template: true }), { result: "published", version: 2 }, FOLLOWERS)
  const lonely = item(target("api", { template: true }), { result: "published", version: 1 })
  const failed = item(target("db", { template: true }), { result: "failed", error: "apt failed" }, FOLLOWERS)
  expect(restartable(job(1, true, [published, lonely, failed]))).toEqual([published])
  expect(restartable(job(1, false, [published]))).toEqual([])
})

test("a page that opens shows the job still running and leaves finished ones", () => {
  const running = job(2, false, [])
  expect(runningJob([job(1, true, []), running])).toBe(running)
  expect(runningJob([job(1, true, [])])).toBeNull()
  expect(runningJob([])).toBeNull()
})

test("a computer shows as updating while the running job has no result for it", () => {
  const dev = target("dev")
  const web = target("web")
  const running = job(1, false, [item(dev, null), item(web, { result: "updated" })])
  expect(isUpdating(running, dev.id)).toBe(true)
  expect(isUpdating(running, web.id)).toBe(false)
  expect(isUpdating(running, "cmp_other")).toBe(false)
  expect(isUpdating({ ...running, finished: true }, dev.id)).toBe(false)
  expect(isUpdating(null, dev.id)).toBe(false)
})

test("a log grows by what each read answers, and starts over where its node dropped lines", () => {
  const first = appendLog(EMPTY_LOG, { from: 0, next: 4, end: 8, text: "one\n" }, 0)
  const second = appendLog({ ...first, failed: true }, { from: 4, next: 8, end: 8, text: "two\n" }, 4)
  expect(second).toEqual({ text: "one\ntwo\n", cut: false, failed: false })
  const trimmed = appendLog(second, { from: 20, next: 26, end: 26, text: "seven\n" }, 8)
  expect(trimmed).toEqual({ text: "seven\n", cut: true, failed: false })
  expect(appendLog(trimmed, { from: 26, next: 32, end: 32, text: "eight\n" }, 26)).toEqual({ text: "seven\neight\n", cut: true, failed: false })
})

test("a page drops the oldest lines of a log that grows past its limit", () => {
  const line = `${"x".repeat(1023)}\n`
  const full = { text: line.repeat(MAX_LOG_CHARS / line.length), cut: false, failed: false }
  const log = appendLog(full, { from: 0, next: 5, end: 5, text: "last\n" }, 0)
  expect(log.cut).toBe(true)
  expect(log.text.length).toBeLessThanOrEqual(MAX_LOG_CHARS / 2)
  expect(log.text.startsWith(line)).toBe(true)
  expect(log.text.endsWith("\nlast\n")).toBe(true)
})
