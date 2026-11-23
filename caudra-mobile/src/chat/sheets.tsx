import { createContext } from "react"

import type { Task } from "@/orchestration/model"

/** Where the background sheet opens: at one task, or at the automations. */
export type BackgroundAt = { kind: "task"; taskId: string } | { kind: "automations" }

/** A sheet over the chat: its controls, its notifications, what runs and
 * waits beside it, its background work, its todo list, one child's
 * conversation, or the actions of one prompt. A child opened from the task
 * list carries its listed `task`, which stands in for a row the session
 * never drew, as for a child in the background. */
export type ChatSheet =
  | { kind: "controls" }
  | { kind: "notifications" }
  | { kind: "activity" }
  | { kind: "background"; at?: BackgroundAt }
  | { kind: "todos" }
  | { kind: "child"; subagentId: string; task?: Task }
  | { kind: "prompt"; key: string }

/** Opens a sheet over the chat the rows belong to. */
export const OpenSheet = createContext<(sheet: ChatSheet) => void>(() => undefined)

/** The session whose rows these are: the root, the session that shows their
 * calls (a child's own, in a child's conversation), and whether they are a
 * child's, whose prompts take no actions. */
export interface RowScope {
  sessionId: string
  callSessionId: string
  nested: boolean
}

export const RowScopeContext = createContext<RowScope | null>(null)
