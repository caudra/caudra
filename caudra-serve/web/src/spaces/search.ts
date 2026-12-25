import type { SpaceId } from "@/spaces/api"
import { PARTS, type Part } from "@/spaces/model"

export const SPACES_PAGE = "/hub/spaces"
export const SPACE_TABS = ["limits", "contents", "activity"] as const
export type SpaceTab = (typeof SPACE_TABS)[number]
/** The tab a space opens on, which the address leaves out. */
export const DEFAULT_TAB: SpaceTab = "limits"
const KEYS = ["space", "tab", "edit", "undo"]

export interface SpacesSearch {
  /** The space whose details show. */
  space?: SpaceId
  tab?: SpaceTab
  /** The part of its limits that is being changed. */
  edit?: Part
  /** The change of the history that is being undone. */
  undo?: number
}

/** Changes the address. A dialog that closes takes the place of its opening, so Back does not open it again. */
export type Go = (change: SpacesSearch, replace?: boolean) => void

/** The address of the Spaces page. Any other key, or a value the page could not show, is dropped. */
export function spacesSearch({ space, tab, edit, undo }: Record<string, unknown>): SpacesSearch {
  return {
    space: typeof space === "string" && space !== "" ? space : undefined,
    tab: SPACE_TABS.find((known) => known === tab && known !== DEFAULT_TAB),
    edit: PARTS.find((part) => part === edit),
    undo: typeof undo === "number" && Number.isSafeInteger(undo) ? undo : undefined,
  }
}

/** The address after `change`. Keys of other pages, such as the Docs panel's, stay. */
export function nextSearch(previous: Record<string, unknown>, change: SpacesSearch): Record<string, unknown> {
  const others = Object.fromEntries(Object.entries(previous).filter(([key]) => !KEYS.includes(key)))
  return { ...others, ...spacesSearch({ ...spacesSearch(previous), ...change }) }
}
