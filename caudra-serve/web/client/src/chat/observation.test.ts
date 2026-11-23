import { expect, test } from "bun:test"

import { NOTICE_NOUN, NOTICES_NOUN, noticeStackSummary, observationParts, quietObservation, TITLE_SEPARATOR } from "./observation"
import type { NoticeItem } from "./types"

const ENVIRONMENT = "Environment"
const DETAIL = "- Working directory: /project"
const TITLES = ["Environment", "Model favorites", "MCP servers", "Build Mode", "Memory"]
const QUIET: NoticeItem = { type: "notice", key: "notice:1", text: ENVIRONMENT, tone: "info", observation: true }

test.each([
  ["a framed reminder reads as its heading and the rest", `<system-reminder>\n# ${ENVIRONMENT}\n\n${DETAIL}\n</system-reminder>`, { title: ENVIRONMENT, body: DETAIL }],
  ["plain text reads as its first line and the rest", `${ENVIRONMENT}\n${DETAIL}`, { title: ENVIRONMENT, body: DETAIL }],
  ["one line has no body", ENVIRONMENT, { title: ENVIRONMENT, body: "" }],
  ["framing alone reads as nothing", "<system-reminder>\n</system-reminder>", { title: "", body: "" }],
])("%s", (_name, text, parts) => {
  expect(observationParts(text)).toEqual(parts)
})

test.each([
  ["an info observation", QUIET, true],
  ["an observation without a tone", { ...QUIET, tone: undefined }, true],
  ["an autopilot observation", { ...QUIET, tone: "autopilot" }, false],
  ["a warning observation", { ...QUIET, tone: "warning" }, false],
  ["an observation carrying decisions", { ...QUIET, decisions: [{}] }, false],
  ["a notice that is no observation", { ...QUIET, observation: undefined }, false],
  ["a notice that ends a turn", { ...QUIET, ended: "stopped" }, false],
] as const)("is quiet: %s", (_name, item, quiet) => {
  expect(quietObservation(item as NoticeItem)).toBe(quiet)
})

test.each([
  [1, `1 ${NOTICE_NOUN}`, TITLES[0], 0],
  [3, `3 ${NOTICES_NOUN}`, TITLES.slice(0, 3).join(TITLE_SEPARATOR), 0],
  [5, `5 ${NOTICES_NOUN}`, TITLES.slice(0, 3).join(TITLE_SEPARATOR), 2],
])("a stack of %i names at most three titles and counts the rest", (size, count, titles, more) => {
  expect(noticeStackSummary(TITLES.slice(0, size))).toEqual({ count, titles, more })
})
