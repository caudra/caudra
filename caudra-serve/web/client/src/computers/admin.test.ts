import { expect, test } from "bun:test"

import { ADMIN_ALLOWED, ADMIN_RESTRICTED, ADMIN_STOP_FIRST, adminBlocked, adminEditable, adminSupported, adminText, DRAFT_ADMIN_DETAIL, FROM_VERSION } from "@/computers/admin"
import type { Computer, Lifecycle, TemplateCatalog } from "@/computers/api"

function lifecycle(kind: Lifecycle["kind"]): Lifecycle {
  return { kind, template: null, pinned: null, system: null, boot: 1, revision: 1, pending: null, deadline_ms: null }
}

test.each<[string, TemplateCatalog | null, boolean]>([
  ["unread", null, false],
  ["outdated", { state: "outdated" }, false],
  ["ready without the admin protocol", { state: "ready", templates: [], launches: true, initialHome: true, admin: false }, false],
  ["ready with it", { state: "ready", templates: [], launches: true, initialHome: true, admin: true }, true],
])("a catalog %s offers administrator access: %p", (_, catalog, supported) => {
  expect(adminSupported(catalog)).toBe(supported)
})

test.each<[string, Pick<Computer, "admin" | "lifecycle">, string | null, boolean]>([
  ["an older node's computer", { lifecycle: undefined }, null, false],
  ["an independent computer", { admin: "restricted", lifecycle: lifecycle("independent") }, ADMIN_RESTRICTED, true],
  ["a computer that predates lifecycles", { admin: "allowed", lifecycle: null }, ADMIN_ALLOWED, true],
  ["a draft", { admin: "restricted", lifecycle: lifecycle("draft") }, `${ADMIN_RESTRICTED}. ${DRAFT_ADMIN_DETAIL}`, true],
  ["a linked computer", { admin: "restricted", lifecycle: lifecycle("linked") }, `${ADMIN_RESTRICTED}. ${FROM_VERSION}`, false],
  ["a disposable computer", { admin: "allowed", lifecycle: lifecycle("disposable") }, `${ADMIN_ALLOWED}. ${FROM_VERSION}`, false],
])("%s reads its administrator access and may change it only when it sets its own", (_, computer, text, editable) => {
  expect(adminText(computer)).toBe(text)
  expect(adminEditable(computer)).toBe(editable)
})

test.each<[Lifecycle["kind"], Computer["state"], string | null]>([
  ["independent", "running", ADMIN_STOP_FIRST],
  ["independent", "paused", ADMIN_STOP_FIRST],
  ["independent", "stopped", null],
  ["independent", "crashed", null],
  ["draft", "running", null],
])("a computer of kind %s that is %s may change its administrator access unless %p", (kind, state, blocked) => {
  expect(adminBlocked({ state, lifecycle: lifecycle(kind) })).toBe(blocked)
})
