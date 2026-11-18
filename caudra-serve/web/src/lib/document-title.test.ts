import { expect, test } from "bun:test"

import { APP_TITLE, documentTitle, type TitlePart } from "#web/lib/document-title"

test.each<[string, number, TitlePart[], string]>([
  ["nothing shown", 0, [], APP_TITLE],
  ["sessions waiting and nothing shown", 2, [], "(2) Caudra"],
  ["a tab and where it lives", 0, ["model.ts", "orca"], "model.ts · orca · Caudra"],
  ["a count ahead of the tab", 1, ["Fix login", "orca", "gpu-box"], "(1) Fix login · orca · gpu-box · Caudra"],
  ["parts left out", 0, ["Fix login", null, undefined, ""], "Fix login · Caudra"],
  ["a place named like the tab", 0, ["orca", "orca"], "orca · Caudra"],
])("%s", (_, needing, parts, expected) => {
  expect(documentTitle(needing, parts)).toBe(expected)
})
