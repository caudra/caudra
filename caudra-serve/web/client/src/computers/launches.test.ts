import { expect, test } from "bun:test"

import type { Computer, ComputerImage, Lifecycle, Template, TemplateSystem } from "@/computers/api"
import { ALREADY_ADDED, copyName, disposableSources, lifetimeText, NOT_A_FILE, NOT_ABSOLUTE, pathProblem, taskState } from "@/computers/launches"
import { DISPOSABLE_PILL, isPreview, kindPill, PREVIEW_PILL, sourceText } from "@/computers/templates"

const TEMPLATE_ID = "cmp_draft"
const DIGEST = "sha256:1"

function system(id: number, state: TemplateSystem["state"], version: number | null): TemplateSystem {
  return { id, template: TEMPLATE_ID, version, state, parent: null, size_bytes: 1, notes: "", sealed_ms: id, published_ms: version === null ? null : id, references: [] }
}

const TEMPLATE: Template = { id: TEMPLATE_ID, name: "web-dev", current: 1, revision: 3, created_ms: 1, source: "local", mirrors: [], systems: [system(1, "published", 1), system(2, "published", 2), system(3, "tested", null)] }

function disposable(system: number | null): Pick<Computer, "id" | "lifecycle"> {
  const lifecycle: Lifecycle = { kind: "disposable", template: null, pinned: null, system, boot: 1, revision: 1, pending: null, deadline_ms: 1 }
  return { id: "cmp_disposable", lifecycle }
}

test("a disposable computer from a published version or an image is no preview, and one from a candidate is", () => {
  expect(isPreview(disposable(3), TEMPLATE)).toBe(true)
  expect(kindPill(disposable(3), TEMPLATE)?.label).toBe(PREVIEW_PILL)
  expect(isPreview(disposable(2), TEMPLATE)).toBe(false)
  expect(isPreview(disposable(2), undefined)).toBe(false)
  expect(isPreview({ lifecycle: { ...disposable(2).lifecycle!, preview: true } }, TEMPLATE)).toBe(true)
  expect(kindPill(disposable(2), TEMPLATE)?.label).toBe(DISPOSABLE_PILL)
  expect(sourceText(disposable(2), TEMPLATE)).toBe("web-dev v2")
  expect(isPreview(disposable(null), undefined)).toBe(false)
  expect(sourceText(disposable(null), undefined)).toBeNull()
})

test("disposable sources list the current version first, then the others newest first, then images a template could start from", () => {
  const draft = { id: TEMPLATE_ID, cpus: 4, memory_mib: 8192, disk_gib: 24, home_gib: 12, capabilities: { desktop: true, a11y: false, user: "ubuntu", recommended_memory_mib: 4096 } } as Computer
  const local = { id: "dev-ubuntu", title: "Ubuntu dev", desktop: false, local_digest: DIGEST, recommended_memory_mib: 2048 } as ComputerImage
  const remote = { id: "desktop-ubuntu", title: "Ubuntu desktop", desktop: true } as ComputerImage
  const sources = disposableSources([TEMPLATE], [local, remote], [draft])
  expect(sources.map((source) => [source.label, source.current, source.desktop])).toEqual([
    ["web-dev v1", true, true],
    ["web-dev v2", false, true],
    ["Ubuntu dev", false, false],
  ])
  expect(sources[0]!.size).toEqual({ size: { cpus: 4, memory_mib: 8192, disk_gib: 24 }, home_gib: 12 })
  expect(sources[2]!.source).toEqual({ kind: "image", image: "dev-ubuntu", digest: DIGEST })
  expect(sources.map((source) => source.recommendedMemoryMib)).toEqual([4096, 4096, 2048])
  expect(sources[2]!.size.size.memory_mib).toBe(4096)
  const replacement = disposableSources([], [{ ...local, local_digest: "sha256:2", recommended_memory_mib: 8192 }], [])
  expect(replacement[0]!.size.size.memory_mib).toBe(8192)
  expect(replacement[0]!.key).not.toBe(sources[2]!.key)
})

test.each([
  ["home/ubuntu/a.txt", NOT_ABSOLUTE],
  ["/home/ubuntu/", NOT_A_FILE],
  ["/home/ubuntu/a.txt", ALREADY_ADDED],
  ["/home/ubuntu/b.txt", null],
])("the path %p to save is refused with %p", (path, problem) => {
  expect(pathProblem(path, ["/home/ubuntu/a.txt"])).toBe(problem)
})

test.each([
  [{ finished: false, code: null, error: null }, "Running"],
  [{ finished: true, code: 0, error: null }, "Exited"],
  [{ finished: true, code: 2, error: null }, "Exited with 2"],
  [{ finished: true, code: null, error: "this disposable computer expired" }, "Ended"],
])("a task %p reads %p", (state, label) => {
  expect(taskState({ output: "", truncated: false, ...state }).label).toBe(label)
})

test("a copy's name stays within a computer name's 63 characters", () => {
  expect(copyName("work")).toBe("work-copy")
  expect(copyName("a".repeat(63))).toHaveLength(63)
})

test.each([
  [15, "15 min"],
  [60, "1 hour"],
  [1440, "24 hours"],
])("a lifetime of %p minutes reads %p", (minutes, text) => {
  expect(lifetimeText(minutes)).toBe(text)
})
