import { useApp } from "@/store"

export const INTEL_KEY = "caudra-editor-intel"
export const AUTO_COMPLETION_KEY = "caudra-editor-auto-completion"
export type IntelPreferences = { enabled: boolean; automaticCompletion: boolean }
export const preferenceKeys = { enabled: INTEL_KEY, automaticCompletion: AUTO_COMPLETION_KEY }
export function useIntelPreferences() {
  return [useApp(state => state.intelPreferences), useApp(state => state.setIntelPreferences)] as const
}
