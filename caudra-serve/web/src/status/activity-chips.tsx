import { createContext, useContext, useState, type ReactNode } from "react"
import { cn } from "cn"
import { BotIcon, MessageCircleQuestionIcon, SquareTerminalIcon, ZapIcon, type LucideIcon } from "lucide-react"

import { Clock } from "#web/chat/clock-leaf"
import { LiveDot, StatusPill, stateTone } from "#web/components/surfaces/status-pill"
import { Sticky, StickyScope } from "#web/components/surfaces/sticky"
import { Popover, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"
import { Sheet, SheetBody, SheetContent, SheetHeader, SheetTitle, SheetTrigger } from "#web/components/ui/sheet"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { ModeMark } from "#web/orchestration/mode-mark"
import { OPENS_SHELL, ownerText, SHELL_COMMAND } from "@/chat/shell-view"
import { HOOKS_LABEL, needsApprovalText } from "@/controls/model"
import type { Activity, Counted, RunningAgent, RunningShell, WaitingChild } from "@/orchestration/activity"
import { stateText } from "@/orchestration/model"
import { useActivity } from "@/orchestration/use-activity"
import { StoreContext } from "@/store"

export const ACTIVITY_LABEL = "Session activity"
export const RUNNING_LABEL = "Running"
export const SHELLS_LABEL = "Shells"
export const WAITING_LABEL = "Waiting for you"
export const ACTIVITY_TITLE = "Activity"
export const RUNNING_AGENTS = "Running subagents"
export const RUNNING_SHELLS = "Running shells"
export const WAITING_AGENTS = "Subagents waiting for you"

export function runningText(count: number): string {
  return `${count} running`
}

export function moreText(count: number): string {
  return `${count} more`
}

export function failedText(count: number): string {
  return `${count} failed`
}

export function armedText(count: number): string {
  return `${count} armed`
}

const CHIP =
  "inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full border bg-background px-2.5 text-xs text-muted-foreground transition-colors hover:bg-muted hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-ring data-[state=open]:bg-muted data-[state=open]:text-foreground pointer-coarse:h-11 [&_svg]:size-3.5 [&_svg]:shrink-0"
const COUNT = "font-medium text-foreground tabular-nums"
const BADGE = "rounded-full px-1.5 text-[0.6875rem] leading-4 font-medium tabular-nums"
const WAITING_BADGE = "bg-amber-500/15 text-amber-700 dark:text-amber-400"
const FAILED_BADGE = "bg-destructive/15 text-destructive"
const NEEDS_APPROVAL = "text-amber-700 dark:text-amber-400"
const ROW =
  "flex w-full min-w-0 flex-col gap-0.5 rounded-md px-2 py-1.5 text-start text-sm hover:bg-muted focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11"
const META = "shrink-0 text-xs text-muted-foreground tabular-nums"

/** Opens the session's controls at its hooks, where the chat offers them. */
export const OpenHooks = createContext<(() => void) | null>(null)

function showsHooks({ armed, needsApproval, unseenFailures }: Activity["hooks"]): boolean {
  return (armed ?? 0) > 0 || needsApproval > 0 || unseenFailures > 0
}

/** Whether `activity` has anything to show. */
export function showsActivity({ agents, shells, waiting, hooks }: Activity): boolean {
  return agents.count > 0 || shells.count > 0 || waiting.length > 0 || showsHooks(hooks)
}

function useOpeners(sessionId: string) {
  const store = useContext(StoreContext)!
  return {
    child: (subagentId: string) => store.getState().openChild(sessionId, subagentId),
    shell: (shell: RunningShell) => store.getState().openShell(sessionId, { callId: shell.callId, lane: shell.subagentId, ...(shell.taskId !== null && { taskId: shell.taskId }) }),
  }
}

function Badge({ className, children }: { className: string; children: ReactNode }) {
  return <span className={cn(BADGE, className)}>{children}</span>
}

function More({ count, shown }: { count: number; shown: number }) {
  if (count <= shown) return null
  return <li className="px-2 py-1 text-xs text-muted-foreground">{moreText(count - shown)}</li>
}

function AgentRow({ agent, open }: { agent: RunningAgent; open: () => void }) {
  return (
    <li>
      <button type="button" className={ROW} onClick={open} data-testid="activity-agent" data-child={agent.open}>
        <span className="flex min-w-0 items-center gap-2">
          <StatusPill size="sm" tone={stateTone(agent.state)} label={stateText(agent.state)} />
          <span className="min-w-0 flex-1 truncate font-medium">{agent.label}</span>
          {agent.background !== null && <ModeMark background={agent.background} />}
          {agent.startedAt !== null && <Clock since={agent.startedAt} className={META} />}
        </span>
        {agent.activity && <span className="truncate text-xs text-muted-foreground">{agent.activity}</span>}
      </button>
    </li>
  )
}

function AgentRows({ sessionId, agents, done }: { sessionId: string; agents: Counted<RunningAgent>; done: () => void }) {
  const opens = useOpeners(sessionId)
  return (
    <ul className="flex flex-col" aria-label={RUNNING_AGENTS}>
      {agents.rows.map((agent) => (
        <AgentRow key={agent.taskId} agent={agent} open={() => { done(); opens.child(agent.open) }} />
      ))}
      <More count={agents.count} shown={agents.rows.length} />
    </ul>
  )
}

function ShellRow({ shell, open }: { shell: RunningShell; open: () => void }) {
  const command = shell.command?.split("\n", 1)[0].trim() || null
  return (
    <li>
      <button type="button" className={ROW} onClick={open} title={shell.command ?? undefined} data-testid="activity-shell" {...{ [OPENS_SHELL]: shell.callId }}>
        <span className="flex min-w-0 items-center gap-2">
          <ModeMark background={shell.background} />
          <span className={cn("min-w-0 flex-1 truncate", command !== null && "font-mono text-xs")}>{command ?? shell.label ?? SHELL_COMMAND}</span>
          {shell.startedAt !== null && <Clock since={shell.startedAt} className={META} />}
          <StatusPill size="sm" tone={stateTone(shell.state)} label={stateText(shell.state)} />
        </span>
        {shell.owner !== null && <span className="truncate ps-5.5 text-xs text-muted-foreground">{ownerText(shell.owner)}</span>}
      </button>
    </li>
  )
}

function ShellRows({ sessionId, shells, done }: { sessionId: string; shells: Counted<RunningShell>; done: () => void }) {
  const opens = useOpeners(sessionId)
  return (
    <ul className="flex flex-col" aria-label={RUNNING_SHELLS}>
      {shells.rows.map((shell) => (
        <ShellRow key={`${shell.subagentId ?? ""}:${shell.callId}`} shell={shell} open={() => { done(); opens.shell(shell) }} />
      ))}
      <More count={shells.count} shown={shells.rows.length} />
    </ul>
  )
}

function WaitingRows({ sessionId, waiting, done }: { sessionId: string; waiting: readonly WaitingChild[]; done: () => void }) {
  const opens = useOpeners(sessionId)
  return (
    <ul className="flex flex-col" aria-label={WAITING_AGENTS}>
      {waiting.map((child) => (
        <li key={child.subagentId}>
          <button type="button" className={ROW} onClick={() => { done(); opens.child(child.subagentId) }} data-testid="activity-waiting-child" data-child={child.subagentId}>
            <span className="flex min-w-0 items-center gap-2">
              <MessageCircleQuestionIcon aria-hidden className="size-3.5 shrink-0 text-amber-600 dark:text-amber-400" />
              <span className="min-w-0 flex-1 truncate font-medium">{child.label}</span>
            </span>
          </button>
        </li>
      ))}
    </ul>
  )
}

function ChipLabel({ icon: Icon, live = false, label, count }: { icon: LucideIcon; live?: boolean; label: string; count: number | null }) {
  return (
    <>
      {live ? <LiveDot /> : <Icon aria-hidden />}
      <span>{label}</span>
      {count !== null && <span className={COUNT}>{count}</span>}
    </>
  )
}

/** A chip that opens a popover of `children`, which `done` closes. */
function PopoverChip({ testId, label, children }: { testId: string; label: ReactNode; children: (done: () => void) => ReactNode }) {
  const [open, setOpen] = useState(false)
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger className={CHIP} data-testid={testId}>
        {label}
      </PopoverTrigger>
      <PopoverContent align="start" className="max-h-[min(28rem,70dvh)] w-80 max-w-[calc(100vw-1rem)] overflow-y-auto p-1">
        {children(() => setOpen(false))}
      </PopoverContent>
    </Popover>
  )
}

function HooksChip({ hooks, open }: { hooks: Activity["hooks"]; open: () => void }) {
  const { armed, needsApproval, unseenFailures: failed } = hooks
  return (
    <button type="button" className={cn(CHIP, needsApproval > 0 && NEEDS_APPROVAL)} onClick={open} data-testid="activity-chip-hooks">
      <ChipLabel icon={ZapIcon} label={HOOKS_LABEL} count={armed || null} />
      {needsApproval > 0 && <Badge className={WAITING_BADGE}>{needsApprovalText(needsApproval)}</Badge>}
      {failed > 0 && <Badge className={FAILED_BADGE}>{failedText(failed)}</Badge>}
    </button>
  )
}

/** The session's activity, each kind a chip of its own. */
function Chips({ sessionId, activity }: { sessionId: string; activity: Activity }) {
  const { agents, shells, waiting, hooks } = activity
  const opens = useOpeners(sessionId)
  const openHooks = useContext(OpenHooks)
  return (
    <>
      {agents.count > 0 && (
        <PopoverChip testId="activity-chip-running" label={<ChipLabel icon={BotIcon} live label={RUNNING_LABEL} count={agents.count} />}>
          {(done) => <AgentRows sessionId={sessionId} agents={agents} done={done} />}
        </PopoverChip>
      )}
      {shells.count > 0 && (
        <PopoverChip testId="activity-chip-shells" label={<ChipLabel icon={SquareTerminalIcon} label={SHELLS_LABEL} count={shells.count} />}>
          {(done) => <ShellRows sessionId={sessionId} shells={shells} done={done} />}
        </PopoverChip>
      )}
      {waiting.length === 1 ? (
        <button type="button" className={CHIP} onClick={() => opens.child(waiting[0].subagentId)} data-testid="activity-chip-waiting">
          <ChipLabel icon={MessageCircleQuestionIcon} label={WAITING_LABEL} count={1} />
        </button>
      ) : (
        waiting.length > 1 && (
          <PopoverChip testId="activity-chip-waiting" label={<ChipLabel icon={MessageCircleQuestionIcon} label={WAITING_LABEL} count={waiting.length} />}>
            {(done) => <WaitingRows sessionId={sessionId} waiting={waiting} done={done} />}
          </PopoverChip>
        )
      )}
      {openHooks !== null && showsHooks(hooks) && (
        <HooksChip hooks={hooks} open={openHooks} />
      )}
    </>
  )
}

function Group({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="flex flex-col">
      <Sticky className="-mx-1 px-3 pb-1 max-lg:-mx-2 max-lg:px-4"><h3 className="text-xs font-medium text-muted-foreground">{title}</h3></Sticky>
      {children}
    </section>
  )
}

/** Every kind of the session's activity, grouped, for the one chip that stands for them all. */
function Groups({ sessionId, activity, done }: { sessionId: string; activity: Activity; done: () => void }) {
  const { agents, shells, waiting, hooks } = activity
  const openHooks = useContext(OpenHooks)
  return (
    <div className="flex flex-col gap-3" data-testid="activity-groups">
      {waiting.length > 0 && (
        <Group title={WAITING_LABEL}>
          <WaitingRows sessionId={sessionId} waiting={waiting} done={done} />
        </Group>
      )}
      {agents.count > 0 && (
        <Group title={RUNNING_LABEL}>
          <AgentRows sessionId={sessionId} agents={agents} done={done} />
        </Group>
      )}
      {shells.count > 0 && (
        <Group title={SHELLS_LABEL}>
          <ShellRows sessionId={sessionId} shells={shells} done={done} />
        </Group>
      )}
      {openHooks !== null && showsHooks(hooks) && (
        <Group title={HOOKS_LABEL}>
          <button type="button" className={ROW} onClick={() => { done(); openHooks() }} data-testid="activity-hooks-row">
            <span className="flex min-w-0 items-center gap-2">
              <ZapIcon aria-hidden className="size-3.5 shrink-0 text-muted-foreground" />
              <span className="min-w-0 flex-1 truncate">{armedText(hooks.armed ?? 0)}</span>
              {hooks.needsApproval > 0 && <Badge className={WAITING_BADGE}>{needsApprovalText(hooks.needsApproval)}</Badge>}
              {hooks.unseenFailures > 0 && <Badge className={FAILED_BADGE}>{failedText(hooks.unseenFailures)}</Badge>}
            </span>
          </button>
        </Group>
      )}
    </div>
  )
}

/** One chip for all of the session's activity: how many run, or else that
 * there is some, with what waits on the user and what failed. It opens the
 * whole list, in a sheet on a phone. */
function Summary({ sessionId, activity }: { sessionId: string; activity: Activity }) {
  const phone = usePhoneLayout()
  const [open, setOpen] = useState(false)
  const running = activity.agents.count + activity.shells.count
  const done = () => setOpen(false)
  const chip = (
    <>
      {running > 0 ? <LiveDot /> : <BotIcon aria-hidden />}
      <span>{running > 0 ? runningText(running) : ACTIVITY_TITLE}</span>
      {activity.waiting.length > 0 && <Badge className={WAITING_BADGE}>{activity.waiting.length}</Badge>}
      {activity.hooks.unseenFailures > 0 && <Badge className={FAILED_BADGE}>{failedText(activity.hooks.unseenFailures)}</Badge>}
    </>
  )
  const groups = <Groups sessionId={sessionId} activity={activity} done={done} />
  if (phone) {
    return (
      <Sheet open={open} onOpenChange={setOpen}>
        <SheetTrigger className={CHIP} data-testid="activity-summary">{chip}</SheetTrigger>
        <SheetContent side="bottom" aria-describedby={undefined} className="max-h-[80dvh] gap-0 pb-[max(1rem,env(safe-area-inset-bottom))]" data-testid="activity-sheet">
          <SheetHeader>
            <SheetTitle>{ACTIVITY_TITLE}</SheetTitle>
          </SheetHeader>
          <SheetBody className="px-2">{groups}</SheetBody>
        </SheetContent>
      </Sheet>
    )
  }
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger className={CHIP} data-testid="activity-summary">
        {chip}
      </PopoverTrigger>
      <PopoverContent align="start" className="max-h-[min(28rem,70dvh)] w-80 max-w-[calc(100vw-1rem)] overflow-y-auto p-1 py-2 [--sticky-inset:-0.5rem] [--sticky-surface:var(--popover)]" data-testid="activity-popover">
        <StickyScope>{groups}</StickyScope>
      </PopoverContent>
    </Popover>
  )
}

/** The session's activity in the chat's status line: a chip for each kind
 * that has any where the line has room, else one chip for them all. */
export function ActivityChips({ sessionId }: { sessionId: string }) {
  const activity = useActivity(sessionId)
  if (!showsActivity(activity)) return null
  return (
    <span className="dock-activity" role="group" aria-label={ACTIVITY_LABEL} data-testid="activity-row">
      <span className="dock-activity-chips">
        <Chips sessionId={sessionId} activity={activity} />
      </span>
      <span className="dock-activity-summary">
        <Summary sessionId={sessionId} activity={activity} />
      </span>
    </span>
  )
}

/** The one chip for all of the session `sessionId`'s activity, for a view
 * that covers the row the chat shows it in. */
export function ActivityTrigger({ sessionId }: { sessionId: string }) {
  const activity = useActivity(sessionId)
  if (!showsActivity(activity)) return null
  return <Summary sessionId={sessionId} activity={activity} />
}
