import { expect, test } from "bun:test"

import type { AppSource, SourceFile } from "@/apps/api"
import { ACTIVE_REVISION, APP } from "@/apps/fixture"
import { shortDigest } from "@/apps/text"
import { revisionChanges, sourceContext } from "./source"

const KEPT = "app.ts"
const EDITED = "tests/notes.json"
const DROPPED = "ui/old.tsx"
const ADDED = "ui/index.tsx"
const PICKED = "export const NOTES = []"

function file(path: string, sha256: string): SourceFile {
  return { path, bytes: sha256.length, sha256, text: sha256, omitted: null }
}

const source = (...files: SourceFile[]): AppSource => ({ revision: ACTIVE_REVISION, files })

test("a revision's changes list each added, removed and changed file in path order, without the ones it kept", () => {
  const base = source(file(KEPT, "a"), file(EDITED, "b"), file(DROPPED, "c"))
  const next = source(file(ADDED, "d"), file(KEPT, "a"), file(EDITED, "e"))
  expect(revisionChanges(base, next).map(({ path, kind }) => [path, kind])).toEqual([
    [EDITED, "changed"],
    [ADDED, "added"],
    [DROPPED, "removed"],
  ])
})

test("against no base every file is added", () => {
  expect(revisionChanges(null, source(file(KEPT, "a"))).map(({ kind, old }) => [kind, old])).toEqual([["added", null]])
})

test.each([
  [3, 3, "3"],
  [3, 7, "3-7"],
])("lines %i to %i cite the app, its revision and the file", (from, to, lines) => {
  const context = sourceContext(APP, ACTIVE_REVISION, KEPT, { text: PICKED, from, to })
  expect(context).toEqual({
    label: `app ${APP}@${shortDigest(ACTIVE_REVISION)}:${KEPT}:${lines}`,
    text: PICKED,
    source: { kind: "file", uri: `app:${APP}@${ACTIVE_REVISION}/${KEPT}`, line: from },
  })
})
