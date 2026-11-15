import type { StateCreator } from "zustand/vanilla"
import type { AppState } from "@/store"
import type { TokenStorage } from "./shell"
import { preferenceKeys, type IntelPreferences } from "@/intel/settings"
import type { Capabilities, Diagnostics, Position, Status } from "@/intel/schema"
import type { WorktreeRef } from "@/center/model"

export type IntelPanel = { kind: "problems"; worktree: WorktreeRef } | { kind: "references"; worktree: WorktreeRef; path: string; position: Position }

export type IntelHostState = {
  phase: "connecting" | "connected" | "disconnected" | "disabled"
  epoch?: string
  status?: Status
  capabilities?: Capabilities
  error?: string
  diagnostics: Record<string, Partial<Record<"disk" | "overlay", Diagnostics>>>
  overlays: Record<string, number>
  drafts: Record<string, number>
  unavailable: Record<string, string>
}
export const emptyIntelHost = (): IntelHostState => ({ phase: "disconnected", diagnostics: {}, overlays: {}, drafts: {}, unavailable: {} })

export function putDiagnostics(state: IntelHostState, report: Diagnostics): IntelHostState {
  if (report.scope === "overlay" && (!Object.hasOwn(state.overlays, report.path) || state.overlays[report.path] !== report.revision)) return state
  const held = Object.hasOwn(state.diagnostics, report.path) ? state.diagnostics[report.path] : {}
  return { ...state, diagnostics: { ...state.diagnostics, [report.path]: { ...held, [report.scope]: report } } }
}

export function pathDiagnostics(state: IntelHostState | undefined, path: string): Diagnostics | undefined {
  const reports = state && Object.hasOwn(state.diagnostics, path) ? state.diagnostics[path] : undefined
  if (state && Object.hasOwn(state.overlays, path)) return reports?.overlay?.revision === state.overlays[path] ? reports.overlay : undefined
  if (state && Object.hasOwn(state.drafts, path)) return undefined
  return reports?.disk
}

export interface IntelState {
  intel: Record<string, IntelHostState>
  intelPreferences: IntelPreferences
  intelPanel: IntelPanel | null
  intelCursors: Record<string, Position>
  setIntelPanel: (panel: IntelPanel | null) => void
  setIntelCursor: (id: string, position: Position | null) => void
  setIntelHost: (key: string, value: IntelHostState | null) => void
  setIntelPreferences: (preferences: Partial<IntelPreferences>) => void
}

export function createIntelSlice(storage: TokenStorage): StateCreator<AppState, [], [], IntelState> {
  const read = (key: string) => { try { return storage.getItem(key) !== "off" } catch { return true } }
  return (set, get) => ({
    intel: {},
    intelPanel: null,
    intelCursors: {},
    setIntelPanel: intelPanel => set({ intelPanel }),
    setIntelCursor: (id, position) => set(state => {
      const previous = state.intelCursors[id]
      if (position && previous?.line === position.line && previous.character === position.character) return state
      const intelCursors = { ...state.intelCursors }
      if (position) intelCursors[id] = position
      else delete intelCursors[id]
      return { intelCursors }
    }),
    intelPreferences: { enabled: read(preferenceKeys.enabled), automaticCompletion: read(preferenceKeys.automaticCompletion) },
    setIntelHost: (key, value) => set(state => {
      const intel = { ...state.intel }
      if (value) intel[key] = value
      else delete intel[key]
      return { intel }
    }),
    setIntelPreferences: preferences => {
      const next = { ...get().intelPreferences, ...preferences }
      for (const key of Object.keys(preferenceKeys) as (keyof IntelPreferences)[]) {
        try { storage.setItem(preferenceKeys[key], next[key] ? "on" : "off") } catch { /* Keep the choice in memory. */ }
      }
      set({ intelPreferences: next })
    },
  })
}
