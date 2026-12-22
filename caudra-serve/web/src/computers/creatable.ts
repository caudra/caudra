import type { NodeId } from "@/lib/node"
import { everyMachine, nodeComputers, nodeOffline, type AppState } from "@/store"

/** Whether a computer may be created on `node` now: it is linked, and has the kernel installed. */
export function canCreate(state: AppState, node: NodeId): boolean {
  return !nodeOffline(state, node) && nodeComputers(state, node).runtime?.installed === true
}

/** Whether a template may be made on `node` now: a computer may be created on it, and it answered templates. */
export function canMakeTemplate(state: AppState, node: NodeId): boolean {
  return canCreate(state, node) && nodeComputers(state, node).templates?.state === "ready"
}

export function creatable(state: AppState): NodeId[] {
  return everyMachine(state).filter((node) => canCreate(state, node))
}

export function templatable(state: AppState): NodeId[] {
  return everyMachine(state).filter((node) => canMakeTemplate(state, node))
}
