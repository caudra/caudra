import { expect, test } from "bun:test"

import type { AppSource, SourceFile } from "@/apps/api"
import { ACTIVE_REVISION, APP } from "@/apps/fixture"
import { shortDigest } from "@/apps/text"
import { KEPT_SOURCES, revisionChanges, sourceContext, sourceReader } from "./source"

const KEPT = "app.ts"
const EDITED = "tests/notes.json"
const DROPPED = "ui/old.tsx"
const ADDED = "ui/index.tsx"
const PICKED = "export const NOTES = []"

function file(path: string, id: string): SourceFile {
  return { path, bytes: id.length, id, text: id, omitted: null }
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

test("a reader shares a read in flight and keeps only the sources used last", async () => {
  const asked: string[] = []
  const read = sourceReader(async (_app, revision) => {
    asked.push(revision)
    return { revision, files: [] }
  })
  const revisions = Array.from({ length: KEPT_SOURCES + 1 }, (_, index) => `revision-${index}`)

  await Promise.all([read(APP, revisions[0]!), read(APP, revisions[0]!)])
  for (const revision of revisions.slice(1)) await read(APP, revision)
  await read(APP, revisions.at(-1)!)
  await read(APP, revisions[0]!)

  expect(asked).toEqual([...revisions, revisions[0]])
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
