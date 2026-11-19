import { expect, test } from "bun:test"
import { receiptFixture, RETRY_AT, type Scenario } from "./fixtures"
import { checksLabel, NOTES, readReview } from "./review"
import { hunkPreviews } from "./turn"

test.each<[Scenario, string, number]>([
  ["green", "success", 3], ["moved", NOTES.movedPr, 3], ["ambiguous", NOTES.unknown, 1], ["no remote", NOTES.unknown, 0],
  ["dirty", NOTES.edits, 3], ["not run", NOTES.notRun, 3], ["old checks", NOTES.otherChecks, 3], ["local behind", NOTES.otherPr, 3],
])("%s: distinguish the checkout from the tested revision", async (scenario, label, requests) => {
  const { forge, local, reads, checks } = receiptFixture(scenario)
  const review = await readReview(forge, local)
  expect(checksLabel(review)).toContain(label)
  expect(reads).toHaveLength(requests)
  if (scenario === "moved" || scenario === "old checks") expect(review.checks).toBeUndefined()
  if (scenario === "ambiguous") expect(review.request).toBeUndefined()
  if (scenario === "green" || scenario === "dirty") expect(review.checks).toEqual(checks)
})

test.each<[Scenario, string]>([
  ["unverified", NOTES.untested], ["unknown", "Checks unavailable"], ["no hub", NOTES.noHub], ["offline", NOTES.offline],
  ["not connected", NOTES.notConnected], ["rate limited", `${NOTES.retry} ${RETRY_AT}`], ["signed out", NOTES.signedOut],
])("%s explains why checks are unknown", async (scenario, note) => {
  const { forge, local } = receiptFixture(scenario)
  const review = await readReview(forge, local)
  expect(checksLabel(review)).toBe(NOTES.unknown)
  expect(review.note).toContain(note)
  expect(review.checks).toBeUndefined()
})

test("an unrecognized remote is not an empty remote list", async () => {
  const { forge, local } = receiptFixture("no remote")
  expect((await readReview(forge, { ...local, remotes: ["origin"] })).note).toBe(NOTES.remoteUnknown)
})

test("a hunk in a patch excerpt names the original file line, also for a deletion", () => {
  const hunks = hunkPreviews({ before: "a\nb", after: "c", excerpt: { old: [[1, 41]], new: [[1, 91]] }, structure: {
    version: 1, engine: "line", stat: { added: 1, removed: 2 }, old_hash: "a".repeat(64), new_hash: "b".repeat(64), moves: [],
    hunks: [{ before_start: 1, after_start: 1, kind: "Rewritten", folds: [], rows: [["~", 1, 1, [], []]] },
      { before_start: 2, after_start: 1, kind: "Edited", folds: [], rows: [["-", 2, []]] }],
  } })
  expect(hunks).toEqual([{ line: 91, side: "new", text: "-a\n+c" }, { line: 42, side: "old", text: "-b" }])
})
