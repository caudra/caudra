import { expect, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"

import { TaskLink } from "./task-link"

test("deep links encode both identifiers and escape their labels", () => {
  const markup = renderToStaticMarkup(
    <TaskLink sessionId="session/other" taskId="task&next">
      <span>&lt;child&gt;</span>
    </TaskLink>
  )
  expect(markup).toContain('href="/sessions/session%2Fother?panel=tasks&amp;task=task%26next"')
  expect(markup).toContain("&lt;child&gt;")
})
