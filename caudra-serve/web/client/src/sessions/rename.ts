import { Refused } from "@/lib/api"
import type { RevertAnchor } from "@/acp/controls"
import type { SessionPatch } from "@/sessions/api"
import type { SessionPlacement } from "@/sessions/meta"

export const RENAME_METHOD = "_caudra/session/rename"
export const RENAME_FEATURE = "session/rename"
export const ARRANGEMENT_FEATURE = "session/list/arrangement"
export const FORK_METHOD = "_caudra/session/fork"
export const RENAMED_NOTIFICATION = "_caudra/session/renamed"
export const RENAME_CLOSED = "Rename is available when the session is closed"
export const RENAME_SESSION = "Rename session"
export const SESSION_TITLE_LABEL = "Session title"
export const SESSION_RENAMED = "Session renamed"
export const RENAME_FAILED = "Could not rename the session"
export const SAVE_LABEL = "Save"
export type RenameParams = { sessionId: string; title: string }
export type ForkParams = { sessionId: string; cwd: string; mcpServers: [] } & ({ messageId?: string; at?: never } | { at: RevertAnchor; messageId?: never })

export function sessionFeatures(meta: unknown): string[] {
  const namespace = meta && typeof meta === "object" && "caudra" in meta ? meta.caudra : null
  const features =
    namespace && typeof namespace === "object" && "features" in namespace
      ? namespace.features
      : null
  return Array.isArray(features) && features.every((feature) => typeof feature === "string")
    ? features
    : []
}

export async function renameSession(
  params: RenameParams,
  patch: (id: string, patch: SessionPatch) => Promise<SessionPlacement>,
  openHere: boolean,
  supportsRename: () => boolean,
  rename: (params: RenameParams) => Promise<{ title: string }>
): Promise<string> {
  try {
    return (await patch(params.sessionId, { title: params.title })).title ?? params.title
  } catch (error) {
    if (!(error instanceof Refused) || error.status !== 409) throw error
    if (!openHere || !supportsRename()) throw new Error(RENAME_CLOSED)
    return (await rename(params)).title
  }
}
