import type { StateCreator } from "zustand/vanilla"
import type { AppState } from "@/store"
import type { TokenStorage } from "./shell"
import { preferenceKeys, type IntelPreferences } from "@/intel/settings"
import type { Capabilities, Diagnostics, Status } from "@/intel/schema"

export type IntelHostState = {
  phase: "connecting" | "connected" | "disconnected" | "disabled"
  epoch?: string
  status?: Status
  capabilities?: Capabilities
  error?: string
  diagnostics: Record<string, Partial<Record<"disk" | "overlay", Diagnostics>>>
  overlays: Record<string, number>
}
export const emptyIntelHost = (): IntelHostState => ({ phase: "disconnected", diagnostics: {}, overlays: {} })

export function putDiagnostics(state: IntelHostState, report: Diagnostics): IntelHostState {
  if (report.scope === "overlay" && (!Object.hasOwn(state.overlays, report.path) || state.overlays[report.path] !== report.revision)) return state
  const held = Object.hasOwn(state.diagnostics, report.path) ? state.diagnostics[report.path] : {}
  return { ...state, diagnostics: { ...state.diagnostics, [report.path]: { ...held, [report.scope]: report } } }
}

export function pathDiagnostics(state: IntelHostState | undefined, path: string): Diagnostics | undefined {
  const reports = state && Object.hasOwn(state.diagnostics, path) ? state.diagnostics[path] : undefined
  if (state && Object.hasOwn(state.overlays, path)) return reports?.overlay?.revision === state.overlays[path] ? reports.overlay : undefined
  return reports?.disk
}

export interface IntelState {
  intel: Record<string, IntelHostState>
  intelPreferences: IntelPreferences
  setIntelHost: (key: string, value: IntelHostState | null) => void
  setIntelPreferences: (preferences: Partial<IntelPreferences>) => void
}

export function createIntelSlice(storage: TokenStorage): StateCreator<AppState, [], [], IntelState> {
  const read = (key: string) => { try { return storage.getItem(key) !== "off" } catch { return true } }
  return (set, get) => ({
    intel: {},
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
