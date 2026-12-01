import { expect, test } from "bun:test"

import { Refused } from "@/lib/api"
import { LINK_SERVICES, type LinkLimits } from "@/limits/api"
import { DEFAULT, draftOf, limitsFailure, limitsOf, STALE_LIMITS } from "@/limits/form"

const UNSET: LinkLimits = { roots: null, allow_new_sessions: null, max_permission_mode: null, services: null }
const SET: LinkLimits = { roots: ["/srv/a", "/srv/b"], allow_new_sessions: false, max_permission_mode: "ask", services: ["terminal"] }
const INVALID = "Each root must be an absolute path"

test.each([["unset", UNSET], ["set", SET]] as const)("limits that are %s come back from the form unchanged", (_, limits) => {
  expect(limitsOf(draftOf(limits))).toEqual(limits)
})

test("unset limits start at the defaults, with every service checked", () => {
  expect(draftOf(UNSET)).toEqual({ roots: "", newSessions: DEFAULT, mode: DEFAULT, services: LINK_SERVICES })
})

test("blank lines and spaces around roots drop out, and every service checked leaves services unset", () => {
  const draft = { ...draftOf(UNSET), roots: "  /srv/a \n\n/srv/b\n" }

  expect(limitsOf(draft)).toEqual({ ...UNSET, roots: ["/srv/a", "/srv/b"] })
})

test.each([
  [412, { kind: "stale", message: STALE_LIMITS }],
  [422, { kind: "invalid", message: INVALID }],
  [503, { kind: "failed", message: INVALID }],
] as const)("a write refused with %d fails as it says", (status, expected) => {
  expect(limitsFailure(new Refused(INVALID, status))).toEqual(expected)
})
