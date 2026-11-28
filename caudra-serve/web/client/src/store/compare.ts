import type { StateCreator } from "zustand/vanilla"

import type { AppState } from "@/store"
import { compareItemLabel, type CompareItem, type CompareSelection } from "@/workbench/compare"

/** Select for Compare's pick, which lasts as long as the page and is never saved. */
export interface CompareState {
  compareSelection: CompareSelection | null
  setCompareSelection: (item: CompareItem) => void
  clearCompareSelection: () => void
  /** The item whose Compare with Revision asks for the revision, while it asks. */
  comparingRevision: CompareItem | null
  setComparingRevision: (item: CompareItem | null) => void
}

export const createCompareSlice: StateCreator<AppState, [], [], CompareState> = (set) => ({
  compareSelection: null,
  setCompareSelection: (item) => set({ compareSelection: { ...item, label: compareItemLabel(item) } }),
  clearCompareSelection: () => set({ compareSelection: null }),
  comparingRevision: null,
  setComparingRevision: (comparingRevision) => set({ comparingRevision }),
})
