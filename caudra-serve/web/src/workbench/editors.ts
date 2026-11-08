import { useSyncExternalStore } from "react"

import type { Document } from "./model"

type Editors = {
  documents: Record<string, Document>
  read: (path: string) => Promise<void>
  refresh: (paths?: ReadonlySet<string>) => Promise<void>
}

const editors = new Map<string, Editors>()
const listeners = new Set<() => void>()
const notify = () => { for (const listener of listeners) listener() }
const subscribe = (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener) } }

export function registerEditors(id: string, value: Editors) {
  editors.set(id, value)
  notify()
  return () => { if (editors.get(id) === value) { editors.delete(id); notify() } }
}

export function useEditors(id: string) {
  return useSyncExternalStore(subscribe, () => editors.get(id))
}
