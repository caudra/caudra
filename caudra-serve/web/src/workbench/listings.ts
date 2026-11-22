import { useSyncExternalStore } from "react"

import type { Tree } from "@/workbench/schema"

/** The listed folders of a worktree, by path. */
export type Folders = Record<string, Tree>

/** A worktree's listed folders, kept apart from the workbench so a folder
 * that lists redraws only what reads the folders, not everything that holds
 * the workbench. */
export class Listings {
  #folders: Folders
  readonly #listeners = new Set<() => void>()

  constructor(folders: Folders = {}) {
    this.#folders = folders
  }

  get = (): Folders => this.#folders

  set = (change: (folders: Folders) => Folders) => {
    const next = change(this.#folders)
    if (next === this.#folders) return
    this.#folders = next
    for (const listener of this.#listeners) listener()
  }

  subscribe = (listener: () => void) => {
    this.#listeners.add(listener)
    return () => { this.#listeners.delete(listener) }
  }
}

export function useFolders(listings: Listings): Folders {
  return useSyncExternalStore(listings.subscribe, listings.get, listings.get)
}

/** What `read` makes of the listed folders, read again whenever one lists.
 * `read` returns a primitive, or the same value while nothing it reads changed. */
export function useFoldersWith<T>(listings: Listings, read: (folders: Folders) => T): T {
  const snapshot = () => read(listings.get())
  return useSyncExternalStore(listings.subscribe, snapshot, snapshot)
}
