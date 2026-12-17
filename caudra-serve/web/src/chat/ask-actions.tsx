import { ClockIcon, EllipsisIcon, MessageSquareIcon, NotebookPenIcon, SquareIcon, XIcon, type LucideIcon } from "lucide-react"
import { useRef, type ComponentProps, type ReactNode } from "react"

import { BTW_CLARIFY_FEATURE, BTW_TASKS_FEATURE } from "@/acp/controls"
import {
  ADD_NOTE,
  ASK_ABOUT,
  ASK_ABOUT_HINT,
  EDIT_NOTE,
  HIDE_NOTE,
  MORE_ASK_ACTIONS,
  NOTE_HINT,
  NOTE_LABEL,
  NOTE_PLACEHOLDER,
  STOP_AGENT,
  STOP_HINT,
  TIP_ASK_ABOUT,
  TIP_NOTE,
  TIP_STOP,
} from "@/chat/ask-words"
import { actionKey, ASK_KEYS, NOTE_BOX, type AskAction } from "#web/chat/attention"
import { clarification, clarifiedTask, suggestable } from "#web/chat/clarify"
import { isDeferred, type AskDraft } from "@/chat/question"
import type { Ask } from "@/chat/types"
import { Button } from "#web/components/ui/button"
import { CardFooter } from "#web/components/ui/card"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuShortcut, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { Textarea } from "#web/components/ui/textarea"
import { useStopFromAsk, type AskSeat, type FooterAction } from "@/headless/asks"
import { sessionFeatures, useApp } from "@/store"

const HINT_SEPARATOR = " · "

export type { AskSeat, FooterAction }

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

/** Opens the side question panel about `ask`'s form, where the session takes one. */
function useAskAbout(sessionId: string, ask: Ask): (() => void) | null {
  const offered = useApp((state) => sessionFeatures(state, sessionId).includes(BTW_CLARIFY_FEATURE))
  const tasks = useApp((state) => sessionFeatures(state, sessionId).includes(BTW_TASKS_FEATURE))
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const context = offered ? clarification(ask) : null
  if (context === null) return null
  const taskId = tasks ? clarifiedTask(ask) : undefined
  const questions = suggestable(ask)
  return () =>
    setBtwOpen(sessionId, { requestId: ask.requestId, context, ...(taskId !== undefined && { taskId }), ...(questions !== null && { questions }) })
}

interface MenuAction {
  action: AskAction
  label: string
  tip: string
  icon: LucideIcon
  run: () => void
  testId: string
}

/** The ask's rarer actions behind an ellipsis. Each also waits, hidden, where its key finds it, and
 * a pick runs once the menu has handed focus back to the ellipsis, so whatever it opens returns there. */
function MoreActions({ actions }: { actions: MenuAction[] }) {
  const trigger = useRef<HTMLButtonElement>(null)
  const picked = useRef<(() => void) | null>(null)
  return (
    <>
      {actions.map(({ action, run }) => (
        <span key={action} hidden {...actionKey(action)} onClick={run} />
      ))}
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button ref={trigger} type="button" variant="ghost" size="icon-sm" aria-label={MORE_ASK_ACTIONS} title={MORE_ASK_ACTIONS}>
            <EllipsisIcon />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent
          align="end"
          onCloseAutoFocus={(event) => {
            const run = picked.current
            picked.current = null
            if (!run) return
            event.preventDefault()
            trigger.current?.focus()
            run()
          }}
        >
          {actions.map(({ action, label, tip, icon: Icon, run, testId }) => (
            <DropdownMenuItem
              key={action}
              title={tip}
              aria-keyshortcuts={ASK_KEYS[action].shortcut}
              onSelect={() => {
                picked.current = run
              }}
              data-testid={testId}
            >
              <Icon aria-hidden />
              {label}
              <DropdownMenuShortcut className="pointer-coarse:hidden" aria-hidden>
                {ASK_KEYS[action].label}
              </DropdownMenuShortcut>
            </DropdownMenuItem>
          ))}
        </DropdownMenuContent>
      </DropdownMenu>
    </>
  )
}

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
  const menu: MenuAction[] = []
  const deferred = isDeferred(ask)
  if (!deferred && later) menu.push({ ...later, action: "later", icon: ClockIcon, testId: "ask-later" })
  if (!deferred && dismiss) menu.push({ ...dismiss, action: "dismiss", icon: XIcon, testId: "ask-dismiss" })
  if (stop) menu.push({ action: "stop", label: STOP_AGENT, tip: TIP_STOP, icon: SquareIcon, run: stop, testId: "ask-stop" })
  return (
    <CardFooter className="flex flex-col items-stretch gap-1">
      {above}
      <div className="flex flex-wrap items-center gap-2">
        {children}
        {about && (
          <KeyedButton
            action="about"
            tip={TIP_ASK_ABOUT}
            variant="outline"
            data-testid="ask-about"
            onClick={(event) => {
              if (event.detail > 0) event.currentTarget.focus()
              about()
            }}
          >
            <MessageSquareIcon aria-hidden />
            {ASK_ABOUT}
          </KeyedButton>
        )}
        {deferred && later !== null && (
          <KeyedButton action="later" tip={later.tip} onClick={later.run} variant="outline" data-testid="ask-later">
            {later.label}
          </KeyedButton>
        )}
        {deferred && dismiss !== null && (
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
          {menu.length > 0 && <MoreActions actions={menu} />}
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
