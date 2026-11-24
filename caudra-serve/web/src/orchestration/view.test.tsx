import { afterEach, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { taskListResultSchema } from "@/sessions/meta"
import { WORKFLOW_LOGS, WORKFLOW_USAGE, WorkflowDetails } from "./panel"
import { TaskLink } from "./task-link"

const LOG = "Reviewing 3 changes"
const TOKENS = "120,000 tokens used"
const list = taskListResultSchema.parse(
  JSON.parse(
    readFileSync(new URL("../sessions/fixtures/acp/task-list-result.json", import.meta.url), "utf8")
  )
)
const [workflow] = list.workflows

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

test("workflow fixture shows its current phase and admitted budget, with usage and logs folded", () => {
  const markup = renderToStaticMarkup(<WorkflowDetails workflow={workflow} select={() => undefined} />)
  const view = document.body.appendChild(document.createElement("div"))
  view.innerHTML = markup
  const phases = [...view.querySelectorAll('[aria-label="Workflow phases"] li')]
  expect(phases.find((phase) => phase.getAttribute("aria-current") === "step")?.textContent).toBe("Review (current)")
  expect(phases.map((phase) => phase.textContent)).toContain("Plan (visited)")
  expect(markup).toContain("release-review · 3/8 agents")
  expect(markup).toContain(WORKFLOW_USAGE)
  expect(markup).toContain(`${WORKFLOW_LOGS} (1)`)
  expect(markup).not.toContain(TOKENS)
  expect(markup).not.toContain(LOG)
})

test("opening the folds shows the workflow's usage and log", async () => {
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<WorkflowDetails workflow={workflow} select={() => undefined} />))
  for (const title of [WORKFLOW_USAGE, `${WORKFLOW_LOGS} (1)`])
    await act(async () => [...container.querySelectorAll("button")].find((button) => button.textContent === title)!.click())

  expect(container.textContent).toContain("3 / 8 agents · 5 remaining")
  expect(container.querySelector("progress")?.getAttribute("value")).toBe("37.5")
  expect(container.textContent).toContain(TOKENS)
  expect(container.textContent).toContain(LOG)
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
