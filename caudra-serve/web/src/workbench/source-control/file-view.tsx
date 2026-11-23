import { useSyncExternalStore } from "react"
import { ListIcon, ListTreeIcon } from "lucide-react"

import { Action } from "./parts"

export const CHANGES_VIEW = "caudra-scm-view"
export const GRAPH_VIEW = "caudra-scm-graph-view"
const LIST = "list"
const TREE = "tree"

const listeners = new Set<() => void>()

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

/** Whether a stored view shows a tree: every value but "list" does. */
export function isTree(stored: string | null): boolean {
  return stored !== LIST
}

export function viewLabel(tree: boolean): string {
  return tree ? "View as List" : "View as Tree"
}

/** Whether the files under the setting `key` show as a tree, and its setter,
 * which every view reading `key` follows at once. */
export function useFileView(key: string): [boolean, (tree: boolean) => void] {
  const tree = useSyncExternalStore(subscribe, () => isTree(localStorage.getItem(key)))
  const setTree = (next: boolean) => {
    localStorage.setItem(key, next ? TREE : LIST)
    for (const listener of listeners) listener()
  }
  return [tree, setTree]
}

/** The icon of the view `viewLabel(tree)` switches to. */
export function ViewIcon({ tree }: { tree: boolean }) {
  return tree ? <ListIcon /> : <ListTreeIcon />
}

export function FileViewAction({ tree, setTree }: { tree: boolean; setTree: (tree: boolean) => void }) {
  return <Action label={viewLabel(tree)} onClick={() => setTree(!tree)}><ViewIcon tree={tree} /></Action>
}
