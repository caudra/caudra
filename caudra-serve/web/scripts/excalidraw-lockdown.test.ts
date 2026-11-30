import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { resolve } from "node:path"

import { excalidrawBuild, excalidrawLockdown, INSERT_IMAGES, LINK_HREF, lockedDown, NEVER_LOCKED, WATCH_IMAGE_INSERTS, type Build } from "./excalidraw-lockdown"

const PACKAGE = resolve(import.meta.dirname, "../node_modules/@excalidraw/excalidraw/dist")
const BUILDS: readonly Build[] = ["dev", "prod"]
/** How each build names the Library's tab in the default sidebar. */
const LIBRARY_TAB: Record<Build, string> = { dev: "tab: LIBRARY_SIDEBAR_TAB2", prod: "tab:L3" }
/** How each build adds the Help dialog's header, which links to the web. */
const HELP_HEADER: Record<Build, string> = { dev: "jsx154(Header, {})", prod: "X(Tne,{})" }
/** How each build draws the previews of a pasted spreadsheet's charts and its plain text. */
const PASTE_PREVIEWS: Record<Build, readonly string[]> = {
  dev: ['svg = await exportScene({\n        type: "canvas",\n        data: {\n          elements,\n', 'type: "canvas",\n        data: {\n          elements: [textElement],'],
  prod: ['type:"canvas",data:{elements:s,files:null}', 'type:"canvas",data:{elements:[r],files:null}'],
}
const LAUNCH_CONSUMER: Record<Build, string> = {
  dev: '"launchQueue" in this.ownerWindow && "LaunchParams" in this.ownerWindow',
  prod: '"launchQueue"in this.ownerWindow&&"LaunchParams"in this.ownerWindow',
}

function entry(build: Build): string {
  return readFileSync(`${PACKAGE}/${build}/index.js`, "utf8")
}

test.each(BUILDS)("the pinned %s build locks down whole", (build) => {
  const locked = lockedDown(entry(build), build)
  expect(locked).not.toContain(LIBRARY_TAB[build])
  expect(locked).not.toContain(LAUNCH_CONSUMER[build])
  expect(locked).not.toContain(HELP_HEADER[build])
  for (const preview of PASTE_PREVIEWS[build]) expect(locked).toContain(preview)
  expect(locked).toContain(`window.${LINK_HREF}?.(`)
  expect(locked).toContain(`${INSERT_IMAGES}:`)
  expect(locked).toContain(`${WATCH_IMAGE_INSERTS}:`)
})

test.each(BUILDS)("a %s build without a place an edit expects fails the lockdown", (build) => {
  expect(() => lockedDown(entry(build).replace(LIBRARY_TAB[build], ""), build)).toThrow("Library")
})

test.each([
  ["/web/node_modules/@excalidraw/excalidraw/dist/prod/index.js", "prod"],
  ["/web/node_modules/@excalidraw/excalidraw/dist/dev/index.js?v=1a2b", "dev"],
  ["/web/node_modules/@excalidraw/excalidraw/dist/prod/chunk-QGKI6IJO.js", null],
  ["/web/src/media/drawing-editor.tsx", null],
])("%s is the entry of the %s build", (id, build) => {
  expect(excalidrawBuild(id)).toBe(build as Build | null)
})

test.each<[string, string | null, boolean, string | null]>([
  ["a build that locked the entry down", `${PACKAGE}/prod/index.js`, true, null],
  ["a build whose bundle took no entry it recognised", null, true, NEVER_LOCKED],
  ["the dev server's prebundle, which may take the entry later", null, false, null],
])("%s passes or fails as it should", (_, id, required, failure) => {
  const plugin = excalidrawLockdown({ required })
  if (id !== null) plugin.transform(entry("prod"), id)
  const errors: string[] = []
  plugin.generateBundle.call({ error: (message: string) => void errors.push(message) })
  expect(errors).toEqual(failure === null ? [] : [failure])
})
