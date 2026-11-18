import { expect, test } from "bun:test"
import { createAppStore } from "@/store"
import { emptyIntelHost, pathDiagnostics, putDiagnostics } from "@/store/intel"
import { AUTO_COMPLETION_KEY, INTEL_KEY } from "@/intel/settings"
import type { Diagnostics } from "@/intel/schema"

const PATH = "__proto__"
const REPORT: Diagnostics = { path: PATH, scope: "disk", items: [], truncated: false }

test("overlay reports win even when empty, and stale or closed overlays are ignored", () => {
  const disk = putDiagnostics(emptyIntelHost(), REPORT)
  expect(pathDiagnostics(disk, PATH)).toEqual(REPORT)
  const open = { ...disk, overlays: { [PATH]: 4 } }
  expect(pathDiagnostics(open, PATH)).toBeUndefined()
  expect(putDiagnostics(open, { ...REPORT, scope: "overlay", revision: 3 })).toBe(open)
  expect(putDiagnostics(disk, { ...REPORT, scope: "overlay", revision: 4 })).toBe(disk)
  expect(putDiagnostics(disk, { ...REPORT, path: "closed.rs", scope: "overlay" })).toBe(disk)
  const overlay = { ...REPORT, scope: "overlay" as const, revision: 4 }
  expect(pathDiagnostics(putDiagnostics(open, overlay), PATH)).toEqual(overlay)
})

test("preferences default on, persist as browser switches, and host state stores no drafts", () => {
  const values = new Map<string, string>([[AUTO_COMPLETION_KEY, "off"]])
  const store = createAppStore({
    storage: { getItem: key => values.get(key) ?? null, setItem: (key, value) => { values.set(key, value) }, removeItem: key => { values.delete(key) } },
    fetch: async () => Response.json([]), openSocket: () => new Promise(() => undefined), route: { read: () => null, write: () => undefined }, schedule: flush => queueMicrotask(flush), newPromptId: () => "prompt", setTimeout: () => () => undefined,
  })
  expect(store.getState().intelPreferences).toEqual({ enabled: true, automaticCompletion: false })
  store.getState().setIntelPreferences({ enabled: false, automaticCompletion: true })
  expect(values.get(INTEL_KEY)).toBe("off")
  expect(values.get(AUTO_COMPLETION_KEY)).toBe("on")
  store.getState().setIntelHost("worktree", emptyIntelHost())
  expect(Object.keys(store.getState().intel.worktree)).toEqual(["phase", "diagnostics", "overlays", "drafts", "unavailable"])
  store.getState().setIntelHost("worktree", null)
  expect(store.getState().intel).toEqual({})
})
