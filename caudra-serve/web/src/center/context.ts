import { createContext, useContext } from "react"

import type { TabId } from "@/center/model"

export interface CenterContextValue {
  /** Whether every pane shows as one, on a narrow screen. */
  flat: boolean
  /** The element `id`'s content renders into, which moves between panes
   * without remounting it. */
  host: (id: TabId) => HTMLElement
}

export const CenterContext = createContext<CenterContextValue | null>(null)

export function useCenter(): CenterContextValue {
  const value = useContext(CenterContext)
  if (value === null) throw new Error("useCenter needs a CenterArea")
  return value
}
