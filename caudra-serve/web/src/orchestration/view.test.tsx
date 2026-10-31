import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { renderToStaticMarkup } from "react-dom/server"

import { taskListResultSchema } from "@/sessions/meta"
import { WorkflowDetails } from "./panel"
import { TaskLink } from "./task-link"

const list = taskListResultSchema.parse(
  JSON.parse(
    readFileSync(new URL("../sessions/fixtures/acp/task-list-result.json", import.meta.url), "utf8")
  )
)

test("workflow fixture shows its current phase, admitted budget, usage and log", () => {
  const markup = renderToStaticMarkup(
    <WorkflowDetails workflow={list.workflows[0]} select={() => undefined} />
  )
  expect(markup).toContain("Review the release")
  expect(markup).toContain('aria-current="step"')
  expect(markup).toContain("Review · current")
  expect(markup).toContain("Plan · visited")
  expect(markup).toContain("3 / 8 agents · 5 remaining")
  expect(markup).toContain('value="37.5"')
  expect(markup).toContain("120,000 tokens used")
  expect(markup).toContain("Reviewing 3 changes")
})

test("deep links encode both identifiers and escape their labels", () => {
  const markup = renderToStaticMarkup(
    <TaskLink sessionId="session/other" taskId="task&next">
      <span>&lt;child&gt;</span>
    </TaskLink>
  )
  expect(markup).toContain('href="/sessions/session%2Fother?panel=tasks&amp;task=task%26next"')
  expect(markup).toContain("&lt;child&gt;")
})
