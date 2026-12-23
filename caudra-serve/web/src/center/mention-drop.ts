import { toast } from "sonner"

import { fileMentions, sendTo, UNTITLED } from "@/sessions/send-to"
import type { WorktreeFile } from "@/sessions/source"
import type { AppState } from "@/store"
import type { DraggedFiles } from "./dnd"

export const MENTION_DROP = "Drop to mention in the chat"

/** The message box under a point, and the session it writes to. */
export type MentionTarget = { sessionId: string; box: DOMRect }

/** The message box at `x`, `y`, which a pane covers with its own drop target during a drag. */
export function mentionTargetAt(x: number, y: number): MentionTarget | null {
  for (const element of document.elementsFromPoint(x, y)) {
    const box = element.closest<HTMLElement>("[data-mention-target]")
    if (box) return { sessionId: box.dataset.mentionTarget!, box: box.getBoundingClientRect() }
  }
  return null
}

/** Mentions `files` in the draft of `sessionId`, or says why it cannot open them. */
export function mentionFiles(state: AppState, sessionId: string, { worktree, root, entries }: DraggedFiles) {
  const session = state.sessions[sessionId]
  if (!session?.cwd) return
  const paths = entries.map(({ path }) => path)
  const source: WorktreeFile = { kind: "file", node: worktree.node, root, path: paths[0]! }
  const sent = sendTo(state, source, { id: sessionId, title: session.title ?? UNTITLED, node: session.node, cwd: session.cwd, group: "suggested", reasons: [] }, fileMentions(source, paths))
  if (!sent.sent && sent.refused !== null) toast.error(sent.refused)
}
