import { expect, test } from "bun:test"

import { observationParts } from "./observation"

const ENVIRONMENT = "Environment"
const DETAIL = "- Working directory: /project"

test.each([
  ["a framed reminder reads as its heading and the rest", `<system-reminder>\n# ${ENVIRONMENT}\n\n${DETAIL}\n</system-reminder>`, { title: ENVIRONMENT, body: DETAIL }],
  ["plain text reads as its first line and the rest", `${ENVIRONMENT}\n${DETAIL}`, { title: ENVIRONMENT, body: DETAIL }],
  ["one line has no body", ENVIRONMENT, { title: ENVIRONMENT, body: "" }],
  ["framing alone reads as nothing", "<system-reminder>\n</system-reminder>", { title: "", body: "" }],
])("%s", (_name, text, parts) => {
  expect(observationParts(text)).toEqual(parts)
})
