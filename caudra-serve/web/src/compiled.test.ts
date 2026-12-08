import { expect, test } from "bun:test"
import { transformAsync } from "@babel/core"
import { readFileSync } from "node:fs"
import { join } from "node:path"

/** The files of the components and hooks that profiles showed drawing most,
 * which draw only what changed while the React Compiler memoizes them. */
const HOT = [
  "annotate/editor.tsx",
  "board/board-tab.tsx",
  "board/lane.tsx",
  "browser/console-drawer.tsx",
  "browser/dom-view.tsx",
  "browser/page.tsx",
  "browser/screencast.tsx",
  "browser/use-browser.ts",
  "browser/views.tsx",
  "center/tab-group.tsx",
  "chat/markdown.tsx",
  "components/shortcuts.tsx",
  "components/workspace.tsx",
  "composer/composer.tsx",
  "hooks/use-quiet-state.ts",
  "sessions/session-list.tsx",
  "sessions/session-row.tsx",
  "sessions/send-to-session.tsx",
  "sessions/use-send-to.ts",
  "workbench/source-control/commit-tab/index.tsx",
  "workbench/source-control/graph-tab/detail.tsx",
  "workbench/source-control/graph-tab/index.tsx",
  "workbench/source-control/graph-tab/table.tsx",
  "workbench/source-control/graph/index.tsx",
  "workbench/source-control/graph/row.tsx",
  "workbench/tree.tsx",
]

/** Why the React Compiler leaves functions of `file` as written, one reason each. */
async function bailouts(file: string): Promise<string[]> {
  const path = join(import.meta.dir, file)
  const reasons: string[] = []
  const logger = {
    logEvent: (_file: string | null, event: { kind: string; detail?: { reason?: string; options?: { reason?: string } } }) => {
      if (event.kind === "CompileError" || event.kind === "PipelineError") reasons.push(event.detail?.options?.reason ?? event.detail?.reason ?? event.kind)
    },
  }
  await transformAsync(readFileSync(path, "utf8"), {
    filename: path,
    babelrc: false,
    configFile: false,
    parserOpts: { plugins: ["typescript", "jsx"] },
    plugins: [["babel-plugin-react-compiler", { panicThreshold: "none", logger }]],
  })
  return reasons
}

test.each(HOT)("the React Compiler memoizes all of %s", async (file) => {
  expect(await bailouts(file)).toEqual([])
})
