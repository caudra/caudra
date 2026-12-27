import { PARTS, type Part } from "@/spaces/model"

export interface SpacesSearch {
  /** The part of the limits that is being changed. */
  edit?: Part
  /** The change of the history that is being undone. */
  undo?: number
}

/** Changes the address. A dialog that closes takes the place of its opening, so Back does not open it again. */
export type Go = (change: SpacesSearch, replace?: boolean) => void

/** The dialog that the address of a page has open. A value the page could not show is dropped. */
export function spacesSearch({ edit, undo }: Record<string, unknown>): SpacesSearch {
  return {
    edit: PARTS.find((part) => part === edit),
    undo: typeof undo === "number" && Number.isSafeInteger(undo) ? undo : undefined,
  }
}

/** The address after `change`. Keys of other pages, such as the Docs panel's, stay. */
export const nextSearch = (previous: Record<string, unknown>, change: SpacesSearch): Record<string, unknown> =>
  ({ ...previous, ...spacesSearch({ ...previous, ...change }) })
