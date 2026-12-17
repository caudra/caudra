import { createContext } from "react"

import type { CallSite } from "@/chat/reveal"
import type { ReviewSource } from "@/chat/review"
import type { ShellTarget } from "@/chat/side-view"
import type { Task } from "@/orchestration/model"

/** Where the background sheet opens: at one task, or at the hooks. */
export type BackgroundAt = { kind: "task"; taskId: string } | { kind: "hooks" }

/** A sheet over the chat: its controls, its notifications, what runs and
 * waits beside it, its background work, its todo list, one child's
 * conversation, what one shell command prints, or the actions of one prompt.
 * A child opened from the task list carries its listed `task`, which stands
 * in for a row the session never drew, as for a child in the background. */
export type ChatSheet =
  | { kind: "controls" }
  | { kind: "notifications" }
  | { kind: "activity" }
  | { kind: "background"; at?: BackgroundAt }
  | { kind: "todos" }
  | { kind: "child"; subagentId: string; task?: Task; focusGuide?: boolean }
  | { kind: "shell"; shell: ShellTarget }
  | { kind: "prompt"; key: string }
  | { kind: "review"; sessionId: string; sources?: ReviewSource[] }

/** Opens a sheet over the chat the rows belong to. */
export const OpenSheet = createContext<(sheet: ChatSheet) => void>(() => undefined)

/** Closes the sheet over the chat and scrolls the conversation that holds a call to it, opening a child's first. */
export const ShowCallInChat = createContext<(site: CallSite) => void>(() => undefined)

/** The session whose rows these are: the root, the session that shows their
 * calls (a child's own, in a child's conversation), whether they are a
 * child's, whose prompts take no actions, and that child by the key the
 * session keeps it under. */
export interface RowScope {
  sessionId: string
  callSessionId: string
  nested: boolean
  lane?: string
}

export const RowScopeContext = createContext<RowScope | null>(null)
