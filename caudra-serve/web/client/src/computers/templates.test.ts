import { expect, test } from "bun:test"

import type { Computer, Lifecycle, Template, TemplateSystem } from "@/computers/api"
import { candidatesOf, capacityText, computersOf, ENDING, fenceOf, kindPill, leftText, pendingDeletionOf, publishReach, templateOf, versionsOf, viewerFenceOf } from "@/computers/templates"

const TEMPLATE_ID = "cmp_draft"
const GIB = 1024 ** 3
const MINUTE_MS = 60_000
const NOW = 1_000_000

function system(id: number, state: TemplateSystem["state"], version: number | null, sealed = id): TemplateSystem {
  return { id, template: TEMPLATE_ID, version, state, parent: null, size_bytes: 1, notes: "", sealed_ms: sealed, published_ms: version === null ? null : sealed, references: [] }
}

const TEMPLATE: Template = {
  id: TEMPLATE_ID,
  name: "web-dev",
  current: 2,
  revision: 7,
  created_ms: 1,
  systems: [system(1, "published", 1), system(2, "published", 2), system(3, "stale", null), system(4, "tested", null), system(5, "retired", null)],
}

function lifecycle(kind: Lifecycle["kind"], overrides: Partial<Lifecycle> = {}): Lifecycle {
  return { kind, template: kind === "disposable" ? null : TEMPLATE_ID, pinned: null, system: null, boot: 3, revision: 1, pending: null, deadline_ms: null, ...overrides }
}

function computer(name: string, life: Lifecycle | null): Pick<Computer, "id" | "name" | "lifecycle"> {
  return { id: name === "draft" ? TEMPLATE_ID : `cmp_${name}`, name, lifecycle: life }
}

test("only computers whose lifecycle boots them again are fenced by their boot", () => {
  expect(fenceOf(computer("old", null))).toBeUndefined()
  expect(fenceOf(computer("own", lifecycle("independent")))).toBeUndefined()
  expect(fenceOf(computer("app", lifecycle("linked")))).toEqual({ id: "cmp_app", boot: 3 })
})

test("a viewer is fenced by the boot of every computer the node told a lifecycle for", () => {
  expect(viewerFenceOf(computer("old", null))).toBeUndefined()
  expect(viewerFenceOf(computer("own", lifecycle("independent")))).toEqual({ id: "cmp_own", boot: 3 })
  expect(viewerFenceOf(computer("app", lifecycle("linked")))).toEqual({ id: "cmp_app", boot: 3 })
})

test("candidates leave out versions and deleted systems, newest first, and versions run newest first", () => {
  expect(candidatesOf(TEMPLATE).map((candidate) => candidate.id)).toEqual([4, 3])
  expect(versionsOf(TEMPLATE).map((version) => version.version)).toEqual([2, 1])
  expect(pendingDeletionOf(TEMPLATE).map((pending) => pending.id)).toEqual([5])
})

test.each([
  [16 * GIB, "16 GiB system disk"],
  [1.5 * GIB, "1.5 GiB system disk"],
])("a system of %p bytes tells its capacity as %p", (bytes, text) => {
  expect(capacityText(bytes)).toBe(text)
})

test("a preview finds its template by the system it boots", () => {
  const preview = computer("preview-1", lifecycle("disposable", { system: 4 }))
  expect(templateOf(preview, [TEMPLATE])?.id).toBe(TEMPLATE_ID)
  expect(computersOf(TEMPLATE, [preview as Computer]).previews).toHaveLength(1)
})

test("a linked computer tells when its next start brings another version, and a pinned one its version", () => {
  expect(kindPill(computer("app", lifecycle("linked", { system: 1 })), TEMPLATE)?.label).toBe("v2 at next start")
  expect(kindPill(computer("app", lifecycle("linked", { system: 2 })), TEMPLATE)).toBeNull()
  expect(kindPill(computer("app", lifecycle("linked", { system: 1, pinned: 1 })), TEMPLATE)?.label).toBe("Pinned to v1")
})

test("a preview's time left counts whole minutes up and says when it ends", () => {
  expect(leftText(NOW + 42 * MINUTE_MS - 1, NOW)).toBe("42 min left")
  expect(leftText(NOW + 65 * MINUTE_MS, NOW)).toBe("1 h 5 min left")
  expect(leftText(NOW + 60 * MINUTE_MS, NOW)).toBe("1 h left")
  expect(leftText(NOW, NOW)).toBe(ENDING)
})

test("publishing names who follows at the next start and who stays pinned", () => {
  const following = computer("app", lifecycle("linked"))
  const pinned = computer("ci", lifecycle("linked", { pinned: 1 }))
  expect(publishReach([following, pinned], 3)).toEqual(["app moves to v3 at its next start.", "ci stays on its pinned version.", "New computers start from v3."])
  expect(publishReach([], 1)).toEqual(["New computers start from v1."])
})
