import { expect, test } from "bun:test"

import { efficiencyQuery, efficiencyReportSchema } from "@/efficiency/api"
import { efficiencyReport, efficiencyTask } from "@/efficiency/fixture"

test("parses a report with labelled and signal-only tasks", () => {
  const report = efficiencyReport([efficiencyTask, { ...efficiencyTask, id: 2, outcome_source: "signal", task_type: null, size: null, effort: "" }])
  expect(efficiencyReportSchema.parse(report)).toEqual(report)
})

test("rejects an unknown version, label, or size, and a task missing a field", () => {
  expect(efficiencyReportSchema.safeParse({ ...efficiencyReport(), version: 2 }).success).toBe(false)
  for (const change of [{ task_type: "chore" }, { size: 0 }, { size: 6 }, { outcome: "failed" }, { turns: 0 }, { cost: -1 }, { duration_ms: undefined }]) {
    expect(efficiencyReportSchema.safeParse(efficiencyReport([{ ...efficiencyTask, ...change } as typeof efficiencyTask])).success).toBe(false)
  }
})

test("the query leaves out an open start and names a project only when chosen", () => {
  expect(efficiencyQuery({ from: null, to: 20, kind: "main" }).toString()).toBe("to=20&kind=main")
  expect(efficiencyQuery({ from: 10, to: 20, kind: "subagent", project: "/home/me/repo" }).toString()).toBe("to=20&kind=subagent&from=10&project=%2Fhome%2Fme%2Frepo")
})
