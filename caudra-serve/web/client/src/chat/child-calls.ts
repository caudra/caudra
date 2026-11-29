import type { ToolCallState } from "@/chat/types"

export const BATCH_TOOL = "batch"
const CODE_TOOL = "code"
/** How `caudra-agent` names the call a batch or snippet runs: `<root>:<index>`. */
const CHILD_SEPARATOR = ":"
const CHILD_ID = /^(.+):(\d+)$/
const SCOPE_SEPARATOR = "/"

type Named = Pick<ToolCallState, "toolName" | "structured">

/** Whether `call` is a call of the tool `name`, by its name or by its card's family. */
export function isTool(call: Named, name: string): boolean {
  return call.toolName === name || call.structured?.card?.family === name
}

/** A call that runs calls of its own, each under an id of its own: a batch or a snippet. */
export function runsCalls(call: Named): boolean {
  return isTool(call, BATCH_TOOL) || isTool(call, CODE_TOOL)
}

/** The id the call `root` runs its `index`th call under. */
export function childCallId(root: string, index: number): string {
  return `${root}${CHILD_SEPARATOR}${index}`
}

/** The scope the card of the `index`th call that a batch or snippet drawn under `scope` ran is drawn
 * under. Its row keeps its pin under it, and Artifacts tells apart by it the versions that the calls
 * of one row showed. */
export function nestedScope(scope: string, index: number): string {
  return `${scope}${SCOPE_SEPARATOR}${index}`
}

/** The indices that lead from the call `root` down to `id`, a call it ran itself or through calls of its own. */
export function childPath(root: string, id: string): number[] {
  return id.slice(root.length + CHILD_SEPARATOR.length).split(CHILD_SEPARATOR).map(Number)
}

/** The call and index `id` names where it reads as one a batch or snippet ran,
 * which only the call it names can confirm. */
export function splitChildId(id: string): { root: string; index: number } | null {
  const match = CHILD_ID.exec(id)
  return match === null ? null : { root: match[1], index: Number(match[2]) }
}
