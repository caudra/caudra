import { BotIcon, EllipsisVerticalIcon, MessageSquareIcon, PencilIcon, SlidersHorizontalIcon, SquareTerminalIcon, TargetIcon } from "lucide-react"
import { Fragment } from "react"
import { useShallow } from "zustand/react/shallow"

import { BTW_FEATURE } from "@/acp/btw"
import { GOAL_STATE_FEATURE } from "@/acp/controls"
import { SessionCards } from "#web/board/named-cards"
import { SESSION_CONTROLS } from "#web/controls/button"
import { AUTOPILOT_ON, goalSummary, pursuedGoal } from "#web/controls/model"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuSeparator, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { RENAME_SESSION, SESSION_MENU } from "#web/lib/menu-labels"
import type { NodeId } from "@/lib/node"
import { machineLine, MachineChip, REACH_ICONS } from "#web/nodes/machine"
import { controlsOf, machineOf, sessionFeatures, terminalRefusal, useApp, type AppState } from "@/store"

export const SIDE_QUESTION = "Side question"
export const OPEN_IN_TERMINAL = "Open in terminal"
const PATH_SEPARATOR = "/"

export const offersSideQuestion = (state: AppState, sessionId: string) => sessionFeatures(state, sessionId).includes(BTW_FEATURE)

/** `path` with a break opportunity after each separator, so a long directory wraps between its folders. */
function breakablePath(path: string) {
  return path.split(PATH_SEPARATOR).map((part, index) => (
    <Fragment key={index}>
      {index > 0 && (
        <>
          {PATH_SEPARATOR}
          <wbr />
        </>
      )}
      {part}
    </Fragment>
  ))
}

/** The goal being pursued or autopilot in one short line, which opens the
 * controls that change them. Nothing for a session without `goal/state`. */
export function GoalChip({ sessionId, openControls }: { sessionId: string; openControls: () => void }) {
  const state = useApp((app) => (sessionFeatures(app, sessionId).includes(GOAL_STATE_FEATURE) ? controlsOf(app, sessionId).goalState : null))
  const summary = state && goalSummary(state)
  if (!state || !summary) return null
  const goal = pursuedGoal(state)
  return (
    <button type="button" className="status-action goal-chip" aria-label={summary} title={summary} onClick={openControls} data-testid="goal-chip" data-phase={goal?.phase ?? undefined}>
      {goal && <TargetIcon aria-hidden />}
      {goal && <span className="goal-chip-text">{goal.condition}</span>}
      {state.autopilot.engaged && <BotIcon aria-hidden />}
      {!goal && <span className="goal-chip-text">{AUTOPILOT_ON}</span>}
    </button>
  )
}

/** The chat's own buttons at the end of its status strip: the active goal,
 * then side question and controls beside a menu of the rest, which also shows
 * the whole directory. A phone keeps those in the menu, with the machine the
 * session works on. */
export function ChatActions({ sessionId, node, cwd, openControls }: { sessionId: string; node: NodeId; cwd: string | null; openControls: () => void }) {
  const phone = usePhoneLayout()
  const sideQuestion = useApp((state) => offersSideQuestion(state, sessionId))
  const machine = useApp(useShallow((state) => (phone ? machineOf(state, node, sessionId) : null)))
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const openInTerminal = useApp((state) => state.openInTerminal)
  const refusal = useApp((state) => {
    const session = state.sessions[sessionId]
    return session && terminalRefusal(state, session)
  })
  const setRenaming = useApp((state) => state.setRenaming)
  return (
    <div className="status-actions">
      <GoalChip sessionId={sessionId} openControls={openControls} />
      <SessionCards sessionId={sessionId} />
      {!phone && <MachineChip node={node} sessionId={sessionId} className="min-w-0 shrink" />}
      {!phone && sideQuestion && (
        <button type="button" className="status-action" aria-label={SIDE_QUESTION} title={SIDE_QUESTION} onClick={() => setBtwOpen(sessionId)} data-testid="open-btw">
          <MessageSquareIcon aria-hidden />
        </button>
      )}
      {!phone && (
        <button type="button" className="status-action" aria-label={SESSION_CONTROLS} title={SESSION_CONTROLS} onClick={openControls} data-testid="open-controls">
          <SlidersHorizontalIcon aria-hidden />
        </button>
      )}
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <button type="button" className="status-action" aria-label={SESSION_MENU} title={SESSION_MENU}>
            <EllipsisVerticalIcon aria-hidden />
          </button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="max-w-[min(32rem,calc(100vw-2rem))]">
          {machine !== null && (
            <DropdownMenuLabel className="flex items-center gap-1.5 text-xs font-normal [&_svg]:size-3.5" data-testid="node-chip" data-reach={machine.reach}>
              {REACH_ICONS[machine.reach]}
              {machineLine(machine)}
            </DropdownMenuLabel>
          )}
          {cwd !== null && (
            <DropdownMenuLabel className="font-mono text-xs font-normal [overflow-wrap:anywhere] text-muted-foreground" data-testid="session-cwd">
              {breakablePath(cwd)}
            </DropdownMenuLabel>
          )}
          {(machine !== null || cwd !== null) && <DropdownMenuSeparator />}
          {phone && sideQuestion && (
            <DropdownMenuItem onSelect={() => setBtwOpen(sessionId)} data-testid="open-btw">
              <MessageSquareIcon />
              {SIDE_QUESTION}
            </DropdownMenuItem>
          )}
          {phone && (
            <DropdownMenuItem onSelect={openControls} data-testid="open-controls">
              <SlidersHorizontalIcon />
              {SESSION_CONTROLS}
            </DropdownMenuItem>
          )}
          <DropdownMenuItem onSelect={() => setRenaming(sessionId)} data-testid="rename-session">
            <PencilIcon />
            {RENAME_SESSION}
          </DropdownMenuItem>
          <DropdownMenuItem disabled={refusal !== null} onSelect={() => void openInTerminal(sessionId)} data-testid="open-in-terminal">
            <SquareTerminalIcon />
            <span className="flex flex-col">
              {OPEN_IN_TERMINAL}
              {refusal && <span className="text-xs text-muted-foreground">{refusal}</span>}
            </span>
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  )
}
