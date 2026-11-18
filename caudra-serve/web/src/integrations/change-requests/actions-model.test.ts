import { expect, test } from "bun:test"
import type { ChangeRequestDetail } from "@/integrations/schema"
import { DESCRIPTOR, DETAIL } from "../testing"
import { defaultMethod, methodStorageKey, primaryAction } from "./actions-model"
import { closeSummary, quickActions, requestKey, sweepModel } from "./sweep-model"

const CAPS = { ...DESCRIPTOR.capabilities, auto_merge: true }
const ARMED = { method: "squash" as const, enabled_by: null }
const CASES: [Partial<ChangeRequestDetail>, ReturnType<typeof primaryAction>][] = [
  [{ state: "merged", draft: true, mergeable: "conflicted", auto_merge: ARMED }, "merged"],
  [{ state: "closed", draft: true, mergeable: "conflicted", auto_merge: ARMED }, "closed"],
  [{ draft: true, mergeable: "conflicted", auto_merge: ARMED }, "conflicted"],
  [{ draft: true, auto_merge: ARMED }, "draft"],
  [{ auto_merge: ARMED, auto_merge_allowed: true, checks: "pending" }, "auto_merge"],
  [{ auto_merge_allowed: true, checks: "pending" }, "enable_auto_merge"],
  [{ auto_merge_allowed: true, checks: "failure" }, "enable_auto_merge"],
  [{ merge_queue: true, checks: "success" }, "enable_auto_merge"],
  [{ auto_merge_allowed: true, checks: "success" }, "merge"],
  [{ auto_merge_allowed: false, checks: "pending" }, "merge"],
]

test.each(CASES)("primary action respects the priority of %j", (fields, expected) => {
  expect(primaryAction({ ...DETAIL, ...fields }, CAPS)).toBe(expected)
})

test("auto-merge requires the capability, but a merge queue never exposes direct merge", () => {
  expect(primaryAction({ ...DETAIL, auto_merge_allowed: true, checks: "pending" }, DESCRIPTOR.capabilities)).toBe("merge")
  expect(primaryAction({ ...DETAIL, merge_queue: true }, DESCRIPTOR.capabilities)).toBe("enable_auto_merge")
})

test("the remembered merge method is used only while allowed and its key includes the host and repo", () => {
  expect(defaultMethod(["merge", "squash"], "squash")).toBe("squash")
  expect(defaultMethod(["rebase"], "squash")).toBe("rebase")
  expect(defaultMethod(["squash", "merge"], null)).toBe("squash")
  expect(defaultMethod([], "merge")).toBeUndefined()
  expect(methodStorageKey({ host: "one", repo: "team/repo" })).not.toBe(methodStorageKey({ host: "two", repo: "team/repo" }))
  expect(methodStorageKey({ host: "one", repo: "team/repo" })).not.toBe(methodStorageKey({ host: "one", repo: "other/repo" }))
})

test("sweeps deduplicate visited rows, ignore ineligible rows, cancel and release", () => {
  let state = sweepModel(null, { type: "start", key: "a", eligible: true })
  state = sweepModel(state, { type: "enter", key: "b", eligible: true })
  state = sweepModel(state, { type: "enter", key: "a", eligible: true })
  state = sweepModel(state, { type: "enter", key: "merged", eligible: false })
  expect(state).toEqual(["a", "b"])
  expect(sweepModel(state, { type: "release" })).toBeNull()
  expect(sweepModel(state, { type: "cancel" })).toBeNull()
  expect(sweepModel(null, { type: "enter", key: "b", eligible: true })).toBeNull()
  expect(sweepModel(null, { type: "start", key: "closed", eligible: false })).toBeNull()
  expect(requestKey({ host: "one", repo: "a", number: 1 })).not.toBe(requestKey({ host: "one", repo: "b", number: 1 }))
})

test("row actions follow state and partial close reports include only three reasons", () => {
  expect(quickActions({ state: "open", draft: false })).toEqual(["close", "merge"])
  expect(quickActions({ state: "open", draft: true })).toEqual(["close", "ready"])
  expect(quickActions({ state: "closed", draft: true })).toEqual(["reopen"])
  expect(quickActions({ state: "merged", draft: false })).toEqual([])
  expect(closeSummary(2, 2, "change request", "!", [])).toEqual({ title: "Closed 2 change requests", description: "" })
  expect(closeSummary(5, 1, "change request", "!", [2, 3, 4, 5].map(number => ({ number, reason: "Refused" })))).toEqual({ title: "Closed 1 of 5 change requests", description: "!2: Refused\n!3: Refused\n!4: Refused" })
})
