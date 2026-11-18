import { useMemo, useSyncExternalStore } from "react"
import { z } from "zod"

import { worktreeKey, type WorktreeRef } from "@/center/model"
import { graphSourceSchema, type GitRefs, type GraphSource } from "@/workbench/schema"

/** The localStorage key of each worktree's graph source, which the panel's graph and the graph tab share. */
export const GRAPH_SOURCE_KEY = "caudra-graph-source"
/** How many worktrees' sources are kept, the least recently chosen dropped first. */
export const MAX_GRAPH_SOURCES = 32
export const AUTO_SOURCE: GraphSource = { source: "auto" }
export const ALL_SOURCE: GraphSource = { source: "all" }

/** Worktree keys and their sources, the most recently chosen first. Auto is never stored. */
const storedSchema = z.array(z.tuple([z.string(), graphSourceSchema]))
type Stored = z.infer<typeof storedSchema>

const listeners = new Set<() => void>()

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

function parseStored(text: string | null): Stored {
  if (text === null) return []
  try {
    const result = storedSchema.safeParse(JSON.parse(text))
    return result.success ? result.data.slice(0, MAX_GRAPH_SOURCES) : []
  } catch {
    return []
  }
}

/** The source stored under `key` in `text`, else Auto. */
export function storedSource(text: string | null, key: string): GraphSource {
  return parseStored(text).find(([stored]) => stored === key)?.[1] ?? AUTO_SOURCE
}

/** `text` with `source` stored under `key` first, or with `key` left out for Auto. */
export function keepSource(text: string | null, key: string, source: GraphSource): string {
  const others = parseStored(text).filter(([stored]) => stored !== key)
  const kept: Stored = source.source === "auto" ? others : [[key, source], ...others]
  return JSON.stringify(kept.slice(0, MAX_GRAPH_SOURCES))
}

/** Whether `refs` still has the branch, remote branch or tag `source` names. Any other source always applies. */
function applies(source: GraphSource, refs: GitRefs | null): boolean {
  if (source.source !== "ref" || !refs) return true
  return [...refs.branches, ...refs.remotes, ...refs.tags].some(ref => ref.name === source.ref)
}

/** The graph source chosen for `worktree`, Auto once the ref it names is
 * gone, and its setter, which every graph of the worktree follows at once. */
export function useGraphSource(worktree: WorktreeRef, refs: GitRefs | null): [GraphSource, (source: GraphSource) => void] {
  const key = worktreeKey(worktree)
  const text = useSyncExternalStore(subscribe, () => localStorage.getItem(GRAPH_SOURCE_KEY))
  const source = useMemo(() => storedSource(text, key), [text, key])
  const setSource = (next: GraphSource) => {
    localStorage.setItem(GRAPH_SOURCE_KEY, keepSource(localStorage.getItem(GRAPH_SOURCE_KEY), key, next))
    for (const listener of listeners) listener()
  }
  return [applies(source, refs) ? source : AUTO_SOURCE, setSource]
}
