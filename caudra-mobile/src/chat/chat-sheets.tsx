import { ROW_LABELS } from "@/chat/row-actions"
import { todosOf } from "@/chat/todos/model"
import { TranscriptContext, useSessionTranscript } from "@/chat/transcript"
import { chatOpenFor, useApp } from "@/store"
import { ActivitySheet } from "~/chat/activity-sheet"
import { BackgroundSheet } from "~/chat/background-sheet"
import { ChildSheet } from "~/chat/child-sheet"
import { ReviewSheet } from "~/chat/review-sheet"
import { RowSheet } from "~/chat/row-sheet"
import { SessionNotificationsSheet } from "~/push/session-notifications"
import { SessionControlsSheet } from "~/chat/session-controls"
import { ShellSheet } from "~/chat/shell-sheet"
import type { ChatSheet } from "~/chat/sheets"
import { TodoSheet } from "~/chat/todo-sheet"

/** The one sheet open over the chat of `sessionId`, if any. */
export function ChatSheets({
  sessionId,
  sheet,
  open,
  close,
  onFullScreen,
}: {
  sessionId: string
  sheet: ChatSheet | null
  open: (sheet: ChatSheet) => void
  close: () => void
  onFullScreen: () => void
}) {
  const session = useApp((state) => state.sessions[sessionId])
  const ready = useApp((state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready")
  const transcript = useSessionTranscript(sessionId)
  switch (sheet?.kind) {
    case "controls":
      return <SessionControlsSheet sessionId={sessionId} open={open} onClose={close} onFullScreen={onFullScreen} />
    case "notifications":
      return <SessionNotificationsSheet sessionId={sessionId} onClose={close} />
    case "activity":
      return <ActivitySheet sessionId={sessionId} open={open} onClose={close} />
    case "background":
      return <BackgroundSheet sessionId={sessionId} at={sheet.at} open={open} onClose={close} />
    case "todos":
      return <TodoSheet items={todosOf(session, null)} task={null} onClose={close} />
    case "child":
      return <ChildSheet key={sheet.subagentId} sessionId={sessionId} subagentId={sheet.subagentId} task={sheet.task} focusGuide={sheet.focusGuide} ready={ready} onClose={close} />
    case "shell":
      return <ShellSheet key={`${sheet.shell.lane ?? ""}:${sheet.shell.callId}`} sessionId={sessionId} shell={sheet.shell} ready={ready} onClose={close} />
    case "prompt":
      return <TranscriptContext value={transcript}><RowSheet target={{ kind: "item", key: sheet.key }} label={ROW_LABELS.prompt} onClose={close} /></TranscriptContext>
    case "review":
      return sheet.sessionId === sessionId ? <ReviewSheet sessionId={sessionId} sources={sheet.sources} onClose={close} /> : null
    default:
      return null
  }
}
