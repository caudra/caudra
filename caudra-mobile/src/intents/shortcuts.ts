import { nodeOf } from "@/lib/node"
import { promptLinkUrl } from "@/navigation/prompt-link"
import { sessionLabel, type ListedSession } from "@/sessions/api"
import type { AppShortcut } from "../../modules/intents"

/** How many of the latest sessions the launcher offers beside New session. */
export const SHORTCUT_SESSIONS = 3
export const NEW_SESSION_SHORTCUT = "new-session"
const NEW_SESSION_LABEL = "New session"
const SESSION_SHORTCUT_PREFIX = "session:"
const SPACES = /\s+/g

/** When `session` last changed, in milliseconds, or 0 when unknown. */
function updated(session: ListedSession): number {
  return Date.parse(session.updatedAt ?? "") || 0
}

/** The `count` sessions of `listed` that changed last, the latest first. */
export function recentSessions(listed: readonly ListedSession[], count: number): ListedSession[] {
  return listed.toSorted((first, second) => updated(second) - updated(first)).slice(0, count)
}

/** The paired server shown, by its id, and the sessions it lists. */
export interface ShownServer {
  id: string
  listed: readonly ListedSession[] | null
}

/** The launcher's shortcuts: New session, then the latest sessions of the server shown, as links under
 * `scheme` that name that server, so they never open a session on another. */
export function appShortcuts(shown: ShownServer | null, scheme: string): AppShortcut[] {
  const newSession = { id: NEW_SESSION_SHORTCUT, label: NEW_SESSION_LABEL, url: promptLinkUrl({ kind: "new", prompt: "" }, scheme) }
  if (shown === null) return [newSession]
  return [
    newSession,
    ...recentSessions(shown.listed ?? [], SHORTCUT_SESSIONS).map((session) => ({
      id: `${SESSION_SHORTCUT_PREFIX}${session.id}`,
      label: sessionLabel(session, null).replace(SPACES, " ").trim() || session.id,
      url: promptLinkUrl({ kind: "session", node: nodeOf(session), session: session.id, prompt: "", server: shown.id }, scheme),
    })),
  ]
}
