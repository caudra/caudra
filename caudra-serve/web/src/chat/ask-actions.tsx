import { MessageSquareIcon, NotebookPenIcon, SquareIcon } from "lucide-react"
import type { ComponentProps, ReactNode } from "react"

import { BTW_CLARIFY_FEATURE, BTW_TASKS_FEATURE } from "@/acp/controls"
import {
  ADD_NOTE,
  ASK_ABOUT,
  ASK_ABOUT_HINT,
  EDIT_NOTE,
  HIDE_NOTE,
  NOTE_HINT,
  NOTE_LABEL,
  NOTE_PLACEHOLDER,
  STOP_AGENT,
  STOP_HINT,
  TIP_ASK_ABOUT,
  TIP_NOTE,
  TIP_STOP,
} from "@/chat/ask-words"
import { actionKey, ASK_KEYS, NOTE_BOX, type AskAction } from "@/chat/attention"
import { askingChild } from "@/chat/children/session"
import { clarification, clarifiedTask } from "@/chat/clarify"
import type { AskDraft } from "@/chat/question"
import type { Ask } from "@/chat/types"
import { Button } from "@/components/ui/button"
import { CardFooter } from "@/components/ui/card"
import { Textarea } from "@/components/ui/textarea"
import { sessionFeatures, useApp } from "@/store"

const HINT_SEPARATOR = " · "

/** What the seat offers the ask it shows. */
export interface AskSeat {
  sessionId: string
  /** Shows the next question put off, or null where no other waits. */
  next: (() => void) | null
  /** Hides every question put off until the person opens them again. */
  putAside: () => void
}

/** One keyed action of the footer: its button's words, its tooltip, and the
 * word the hint row gives its key. */
export interface FooterAction {
  label: string
  tip: string
  hint: string
  run: () => void
}

/** A note that rides with the answer or the dismissal, written in the box `id` names. */
export interface FooterNote {
  id: string
  draft: AskDraft
  edit: (change: Partial<AskDraft>) => void
}

function KeyedButton({ action, tip, ...props }: { action: AskAction; tip: string } & ComponentProps<typeof Button>) {
  return <Button type="button" size="sm" title={`${tip} (${ASK_KEYS[action].label})`} {...actionKey(action)} {...props} />
}

function noteLabel(draft: AskDraft): string {
  if (draft.noting) return HIDE_NOTE
  return draft.note.trim() === "" ? ADD_NOTE : EDIT_NOTE
}

/** The box the note is written in, while it is open. */
export function NoteBox({ note }: { note: FooterNote | null }) {
  if (note === null || !note.draft.noting) return null
  return (
    <Textarea
      id={note.id}
      autoFocus
      aria-label={NOTE_LABEL}
      placeholder={NOTE_PLACEHOLDER}
      value={note.draft.note}
      onChange={(event) => note.edit({ note: event.target.value })}
      className="min-h-12 text-sm"
      data-testid="ask-note"
      {...NOTE_BOX}
    />
  )
}

/** Stops what asked `ask`, while it works: the child that asked, or else the
 * session's run. Its note goes to the composer. */
function useStopFromAsk(sessionId: string, ask: Ask): (() => void) | null {
  const asker = askingChild(ask)
  const working = useApp((state) => {
    const session = state.sessions[sessionId]
    if (asker === null) return session?.turn != null
    return session?.readiness === "ready" && session.subagents.some((row) => row.id === asker && row.state === "working" && !row.stopping)
  })
  const stopFromAsk = useApp((state) => state.stopFromAsk)
  return working ? () => stopFromAsk(sessionId, ask.requestId, asker) : null
}

/** Opens the side question panel about `ask`'s form, where the session takes one. */
function useAskAbout(sessionId: string, ask: Ask): (() => void) | null {
  const offered = useApp((state) => sessionFeatures(state, sessionId).includes(BTW_CLARIFY_FEATURE))
  const tasks = useApp((state) => sessionFeatures(state, sessionId).includes(BTW_TASKS_FEATURE))
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const context = offered ? clarification(ask) : null
  if (context === null) return null
  const taskId = tasks ? clarifiedTask(ask) : undefined
  return () => setBtwOpen(sessionId, { requestId: ask.requestId, context, ...(taskId !== undefined && { taskId }) })
}

/** An ask's footer: anything `above` its buttons, its answers, then Later
 * and Dismiss, and at the end the note, a side question about the form, and
 * Stop, with a row naming their keys where a keyboard has them.
 * An ask that offers no note or no Later passes null. */
export function AskFooter({
  children,
  ask,
  seat,
  later,
  dismiss,
  note,
  above,
}: {
  children: ReactNode
  ask: Ask
  seat: AskSeat
  later: FooterAction | null
  dismiss: FooterAction | null
  note: FooterNote | null
  above?: ReactNode
}) {
  const stop = useStopFromAsk(seat.sessionId, ask)
  const about = useAskAbout(seat.sessionId, ask)
  const hints = [
    later && `${ASK_KEYS.later.label} ${later.hint}`,
    note && `${ASK_KEYS.note.label} ${NOTE_HINT}`,
    about && `${ASK_KEYS.about.label} ${ASK_ABOUT_HINT}`,
    stop && `${ASK_KEYS.stop.label} ${STOP_HINT}`,
    dismiss && `${ASK_KEYS.dismiss.label} ${dismiss.hint}`,
  ].filter(Boolean)
  return (
    <CardFooter className="flex flex-col items-stretch gap-1">
      {above}
      <div className="flex flex-wrap items-center gap-2">
        {children}
        {later !== null && (
          <KeyedButton action="later" tip={later.tip} onClick={later.run} variant="outline" data-testid="ask-later">
            {later.label}
          </KeyedButton>
        )}
        {dismiss !== null && (
          <KeyedButton action="dismiss" tip={dismiss.tip} onClick={dismiss.run} variant="outline">
            {dismiss.label}
          </KeyedButton>
        )}
        <span className="ml-auto flex flex-wrap gap-2">
          {note !== null && (
            <KeyedButton
              action="note"
              tip={TIP_NOTE}
              variant="ghost"
              aria-label={noteLabel(note.draft)}
              aria-expanded={note.draft.noting}
              aria-controls={note.id}
              onClick={(event) => {
                if (note.draft.noting) event.currentTarget.focus()
                note.edit({ noting: !note.draft.noting })
              }}
              data-testid="ask-note-toggle"
            >
              <NotebookPenIcon aria-hidden />
              <span className="ask-action-label">{noteLabel(note.draft)}</span>
            </KeyedButton>
          )}
          {about !== null && (
            <KeyedButton action="about" tip={TIP_ASK_ABOUT} onClick={about} variant="ghost" aria-label={ASK_ABOUT} data-testid="ask-about">
              <MessageSquareIcon aria-hidden />
              <span className="ask-action-label">{ASK_ABOUT}</span>
            </KeyedButton>
          )}
          {stop !== null && (
            <KeyedButton action="stop" tip={TIP_STOP} onClick={stop} variant="ghost" aria-label={STOP_AGENT} data-testid="ask-stop">
              <SquareIcon aria-hidden className="size-3 fill-current" />
              <span className="ask-action-label">{STOP_AGENT}</span>
            </KeyedButton>
          )}
        </span>
      </div>
      {hints.length > 0 && (
        <p className="text-xs text-muted-foreground pointer-coarse:hidden" aria-hidden data-testid="ask-keys">
          {hints.join(HINT_SEPARATOR)}
        </p>
      )}
    </CardFooter>
  )
}
