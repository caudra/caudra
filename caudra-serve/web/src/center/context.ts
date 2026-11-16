import { createContext, useContext, type ComponentType } from "react"

import type { TabId } from "@/center/model"

export interface CenterContextValue {
  /** Whether every pane shows as one, on a narrow screen. */
  flat: boolean
  /** The element `id`'s content renders into, which moves between panes
   * without remounting it. */
  host: (id: TabId) => HTMLElement
  /** What the flat tab bar shows before its tabs and after its buttons, in place of a phone's top bar. */
  edges?: TabBarEdges
}

export interface TabBarEdges {
  Start: ComponentType
  End: ComponentType
}

export const CenterContext = createContext<CenterContextValue | null>(null)

export function useCenter(): CenterContextValue {
  const value = useContext(CenterContext)
  if (value === null) throw new Error("useCenter needs a CenterArea")
  return value
}
