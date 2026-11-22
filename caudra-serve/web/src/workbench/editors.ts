import { useSyncExternalStore } from "react"

import type { Worktree } from "@/projects/api"
import type { workbenchClient } from "@/workbench/client"
import type { Workbench } from "./use-workbench"

/** A worktree's open files and tree, which its host keeps for the tabs and
 * panels that show them. The titles and times of the worktree's sessions are
 * those listed when it last changed otherwise, so read them from the store. */
export interface HostedWorkbench {
  worktree: Worktree
  client: ReturnType<typeof workbenchClient>
  workbench: Workbench
}

const hosted = new Map<string, HostedWorkbench>()
const listeners = new Set<() => void>()
const notify = () => { for (const listener of listeners) listener() }
const subscribe = (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener) } }

export function publishWorkbench(key: string, value: HostedWorkbench) {
  hosted.set(key, value)
  notify()
}

export function retractWorkbench(key: string) {
  if (hosted.delete(key)) notify()
}

export function hostedWorkbench(key: string): HostedWorkbench | undefined {
  return hosted.get(key)
}

export function useHostedWorkbench(key: string | null): HostedWorkbench | undefined {
  return useSyncExternalStore(subscribe, () => (key === null ? undefined : hosted.get(key)))
}

/** What `read` makes of the hosted workbenches, read again whenever one
 * changes. `read` returns a primitive, or the same value while nothing changed. */
export function useHosted<T>(read: () => T): T {
  return useSyncExternalStore(subscribe, read)
}
