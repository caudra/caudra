import type { Send } from "@/lib/api"
import type { NodeId } from "@/lib/node"
import { mediaUrl, type SheetOutput, type StoredMedia } from "@/media/schema"
import { SESSION_FIELD } from "@/media/source"

/** The largest workbook a revert writes back, which is the most a worktree write takes. */
export const MAX_REVERT_BYTES = 8 * 1024 * 1024

/** Why a turn's changes cannot be reverted from a view now: the view is on a phone, the turn made
 * the file, something else changed the file between the turn's writes, the file it started from is
 * too large to write back, a turn writes the file now, the view holds unsaved edits, the file is
 * already back to how the turn found it, or it changed since the turn left it. */
export type RevertBlock = "phone" | "created" | "gap" | "large" | "agent" | "unsaved" | "reverted" | "changed"

/** What a view knows that a revert depends on. `disk` is the file's hash as the view last read or
 * saved it, null while it knows none. */
export interface RevertView {
  phone: boolean
  agent: boolean
  unsaved: boolean
  disk: string | null
}

/** A revert that can run: the stored version the turn started from, and the version the file must
 * still hold for the write to go through. */
export interface Revert {
  preimage: StoredMedia
  expected: string
}

/** Where the stored version a revert reads lives: its node and instance, and the session whose
 * calls stored it. */
export interface RevertSource {
  node?: NodeId
  instance?: string
  session: string
}

/** Writes `bytes` over the file while it still holds the version `expected`, answering the hash
 * written. */
export type WriteBack = (bytes: Uint8Array<ArrayBuffer>, expected: string) => Promise<{ hash: string }>

/** Whether the writes `outputs` made, in the order they ran, can go back to the version the first
 * started from, from a view that stands as `view` says: a revert, or why not. The writes must chain,
 * each starting from the version the one before left, and the file must still hold the last. */
export function revertCheck(outputs: readonly SheetOutput[], view: RevertView): { revert: Revert } | { blocked: RevertBlock } {
  const first = outputs[0]
  const last = outputs.at(-1)
  const preimage = first?.before_media
  if (view.phone) return { blocked: "phone" }
  if (first === undefined || last === undefined || preimage === undefined || first.action === "create" || first.copied_from !== undefined) return { blocked: "created" }
  if (outputs.some((output, index) => index > 0 && output.before_media?.sha256 !== outputs[index - 1].media.sha256)) return { blocked: "gap" }
  if (preimage.bytes > MAX_REVERT_BYTES) return { blocked: "large" }
  if (view.agent) return { blocked: "agent" }
  if (view.unsaved) return { blocked: "unsaved" }
  if (view.disk === preimage.sha256) return { blocked: "reverted" }
  if (view.disk !== last.media.sha256) return { blocked: "changed" }
  return { revert: { preimage, expected: last.media.sha256 } }
}

/** Reads the version `revert` starts from out of the media store through `send` and writes it back
 * with `write`, which refuses once the file no longer holds the version the turn left. Answers the
 * hash written. */
export async function revertTurn({ preimage, expected }: Revert, { node, instance, session }: RevertSource, send: Send, write: WriteBack): Promise<string> {
  const url = mediaUrl(preimage.sha256, node, instance)
  const response = await send(`${url}${url.includes("?") ? "&" : "?"}${new URLSearchParams({ [SESSION_FIELD]: session })}`)
  const { hash } = await write(new Uint8Array(await response.arrayBuffer()), expected)
  return hash
}
