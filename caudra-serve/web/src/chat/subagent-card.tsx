import { SquareIcon } from "lucide-react"
import { useContext, useState, type ReactNode } from "react"

import { useBackgroundAction } from "#web/chat/children/background-child"
import { COPY_SKIP } from "#web/chat/selection-markdown"
import { Details, Entries } from "#web/chat/tools/bodies/kit"
import { ToolRow } from "#web/chat/tools/row"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { CANCEL_SUBAGENT, STOP_FAILED, STOP_KEEPS, STOP_TASK, STOPPING_CHILD } from "@/chat/children/words"
import { ServicesContext, useChildCalls } from "@/chat/transcript"

export function openTranscriptText(calls: number): string {
  return `Open transcript · ${calls} calls`
}

export function childMenuLabel(label: string): string {
  return `Actions for ${label}`
}

export const CHILD_MENU = "child-menu"

type ChildKind = "subagent" | "task"

interface ChildMenuProps {
  /** The session that runs a subagent, which a move to the background asks. */
  sessionId?: string
  id: string
  kind: ChildKind
  label: string
  active: boolean
  /** It is in the background already, so it has nowhere to move. */
  background?: boolean
}

/** What a running child's menu offers: stopping it, once the reader
 * confirms in `confirm`, and moving a subagent to the background where its
 * session can. `say` gets what went wrong. A card whose row has a menu of its
 * own puts these in that one. */
export function useChildMenu({ sessionId, id, kind, active, background = false }: Omit<ChildMenuProps, "label">, say: (text: string | null) => void): { actions: RowAction[]; confirm: ReactNode } {
  const { stopChild } = useContext(ServicesContext)
  const [stopping, setStopping] = useState(false)
  const [confirming, setConfirming] = useState(false)
  const move = useBackgroundAction(sessionId, id, say)
  const stopLabel = kind === "task" ? STOP_TASK : CANCEL_SUBAGENT
  const stop = () => {
    if (!stopChild) return
    setStopping(true)
    say(null)
    void stopChild(id, kind)
      .catch((error: unknown) => say(error instanceof Error ? error.message : STOP_FAILED))
      .finally(() => setStopping(false))
  }
  const actions: RowAction[] = []
  if (active && stopChild) actions.push({ label: stopping ? STOPPING_CHILD : stopLabel, icon: SquareIcon, destructive: true, disabled: stopping, movesFocus: true, onSelect: () => setConfirming(true), testId: "stop-child" })
  if (active && !background && move !== null) actions.push(move)
  const confirm = <ConfirmAction open={confirming} onOpenChange={setConfirming} title={`${stopLabel}?`} detail={STOP_KEEPS[kind]} confirm={stopLabel} onConfirm={stop} testId="confirm-stop-child" />
  return { actions, confirm }
}

/** The menu of a running child's card, which draws nothing while it offers nothing. */
export function ChildMenu({ label, say, ...menu }: ChildMenuProps & { say: (text: string | null) => void }) {
  const { actions, confirm } = useChildMenu(menu, say)
  if (actions.length === 0) return null
  return (
    <>
      <RowMenu label={childMenuLabel(label)} actions={actions} testId={CHILD_MENU} />
      {confirm}
    </>
  )
}

/** The row under a child's card: the ways into its work, `children`, then
 * its menu, and what the menu's last action said went wrong. */
export function ChildActions({ children, ...menu }: ChildMenuProps & { children?: ReactNode }) {
  const [said, say] = useState<string | null>(null)
  return (
    <>
      <div className="delegation-actions" {...{ [COPY_SKIP]: true }}>
        {children}
        <ChildMenu {...menu} say={say} />
      </div>
      {said && (
        <p role="alert" className="delegation-error">
          {said}
        </p>
      )}
    </>
  )
}

/** A child's calls, folded under how many there are. */
export function ChildCalls({ id }: { id: string }) {
  const tools = useChildCalls(id)
  if (tools.length === 0) return null
  return (
    <Details title={openTranscriptText(tools.length)}>
      <Entries entries={tools}>{(key) => <ToolRow key={key} id={key} />}</Entries>
    </Details>
  )
}

/** A child's calls, and the menu that stops it or moves it to the background while it works. */
export function ChildControls({ id, kind, active, background = false }: { id: string; kind: ChildKind; active: boolean; background?: boolean }) {
  const { sessionId } = useContext(ServicesContext)
  return (
    <div className="flex flex-col gap-2">
      <ChildCalls id={id} />
      {active && <ChildActions sessionId={sessionId} id={id} kind={kind} label={id} active background={background} />}
    </div>
  )
}
