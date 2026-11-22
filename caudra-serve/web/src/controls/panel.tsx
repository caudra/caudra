import {
  BanIcon,
  BotIcon,
  CheckCheckIcon,
  CheckIcon,
  CircleXIcon,
  CpuIcon,
  HistoryIcon,
  PauseIcon,
  PencilIcon,
  PlayIcon,
  PlusIcon,
  PowerIcon,
  PowerOffIcon,
  RefreshCwIcon,
  Rows3Icon,
  SlidersHorizontalIcon,
  SquareIcon,
  TargetIcon,
  Undo2Icon,
  WorkflowIcon,
  XIcon,
  ZapIcon,
} from "lucide-react"
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react"

import {
  AUTOMATION_FEATURE,
  AUTOPILOT_FEATURE,
  GOAL_FEATURE,
  GOAL_STATE_FEATURE,
  LIVE_SWITCH_FEATURE,
  NO_GOAL_STATE,
  RETRY_NOW_FEATURE,
  UNREVERT_FEATURE,
  REVERT_AT_FEATURE,
  WORKFLOW_FEATURE,
  automationList,
  unseenFailures,
  workflowCatalog,
  workflowRuns,
  type ActiveGoal,
  type AutomationEntry,
  type ControlResult,
  type GoalState,
  type WorkflowEntry,
  type WorkflowRun,
} from "@/acp/controls"
import { DENSITIES, DENSITY_GROUP, DENSITY_LABELS, DENSITY_NOTES, setDensity, useDensity } from "#web/chat/density"
import { SidePanel, SidePanelBody } from "#web/components/side-panel"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { StatusPill, stateTone } from "#web/components/surfaces/status-pill"
import {
  ARM_LABEL,
  AUTOMATIONS_LABEL,
  AUTOMATIONS_PAUSED_TEXT,
  AUTOMATIONS_RESUMED_TEXT,
  AUTOPILOT_HINT,
  AUTOPILOT_LABEL,
  AUTOPILOT_SETS_GOAL,
  AUTOPILOT_STATES,
  AUTOPILOT_STOPPED_TEXT,
  CANCEL_LABEL,
  CLEAR_GOAL_LABEL,
  DISARM_LABEL,
  DISMISS_GOAL_LABEL,
  ENGAGE_AUTOPILOT,
  GOAL_CONDITION_LABEL,
  GOAL_LABEL,
  GOAL_PLACEHOLDER,
  IDLE_HINT,
  NEW_GOAL_LABEL,
  PAUSE_ALL_LABEL,
  REPLACE_GOAL_LABEL,
  REPLACE_GOAL_SUBMIT,
  RESUME_ALL_LABEL,
  RUN_ACTION_LABELS,
  SET_BY_AUTOPILOT,
  SET_GOAL_LABEL,
  STOP_AUTOPILOT,
  checksText,
  goalStatus,
  lastCheckText,
  mergedRuns,
  runActions,
  UNDO_REVERT_LABEL,
  WORKFLOW_STARTED_TEXT,
  WORKFLOWS_LABEL,
  workflowEntryLabel,
} from "@/controls/model"
import {
  AUTOMATION_STATES,
  CANCEL_RUN,
  CLEAR_GOAL_DETAIL,
  CLEAR_GOAL_TITLE,
  CONTROLS_DETAIL,
  GOAL_ACTIONS,
  NO_AUTOMATIONS,
  NO_WORKFLOWS,
  setAtText,
} from "#web/controls/model"
import type { ControlsSection } from "#web/controls/button"
import { ControlSection, LiveSwitch, RetryNow, SaidLine, SELECT_STYLE } from "#web/controls/parts"
import { useControl } from "@/headless/use-control"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Toggle } from "#web/components/ui/toggle"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { useClickOutside } from "#web/hooks/use-click-outside"
import { hideKeyboard } from "#web/lib/soft-keyboard"
import { chatOpenFor, controlsOf, sessionFeatures, useApp } from "@/store"

type Act = (request: () => Promise<string | null>) => void

const SECTION_TITLES: Record<ControlsSection, string> = { automations: AUTOMATIONS_LABEL }

function goalTone(goal: ActiveGoal) {
  if (goal.phase === "stalled") return "error"
  if (goal.phase === "checking") return "busy"
  if (goal.phase === "finished") return goal.lastVerdict === "impossible" ? "error" : "ok"
  return stateTone(goal.phase ?? "")
}

/** A row's ⋯ menu in which the action given `ask` asks before `onConfirm`
 * runs. The panel stays open while it asks, and the keyboard returns to the
 * menu afterwards. */
function ConfirmingMenu({
  label,
  actions,
  title,
  detail,
  confirm,
  disabled,
  onConfirm,
}: {
  label: string
  actions: (ask: () => void) => RowAction[]
  title: string
  detail: string
  confirm: string
  disabled: boolean
  onConfirm: () => void
}) {
  const [confirming, setConfirming] = useState(false)
  const menu = useRef<HTMLDivElement>(null)
  return (
    <div ref={menu} data-confirming={confirming || undefined}>
      <RowMenu label={label} actions={actions(() => setConfirming(true))} />
      <ConfirmAction
        title={title}
        detail={detail}
        confirm={confirm}
        open={confirming}
        onOpenChange={(open) => {
          setConfirming(open)
          if (!open) requestAnimationFrame(() => menu.current?.querySelector("button")?.focus())
        }}
        onConfirm={() => { if (!disabled) onConfirm() }}
      />
    </div>
  )
}

/** A condition field that sets the goal on Enter or with `submit`, and offers `extra` beside it. */
function GoalForm({
  condition,
  setCondition,
  submit,
  disabled,
  autoFocus = false,
  extra,
  onSubmit,
}: {
  condition: string
  setCondition: (condition: string) => void
  submit: string
  disabled: boolean
  autoFocus?: boolean
  extra?: ReactNode
  onSubmit: (condition: string) => void
}) {
  const text = condition.trim()
  return (
    <form
      className="flex flex-wrap gap-2"
      onSubmit={(event) => {
        event.preventDefault()
        if (text && !disabled) onSubmit(text)
      }}
    >
      <Input
        value={condition}
        onChange={(event) => setCondition(event.target.value)}
        aria-label={GOAL_CONDITION_LABEL}
        placeholder={GOAL_PLACEHOLDER}
        autoFocus={autoFocus}
        className="h-9 flex-1 basis-48 text-base md:text-sm"
      />
      <div className="flex flex-wrap gap-2">
        <Button type="submit" size="lg" disabled={disabled || !text}>
          <CheckIcon aria-hidden />
          {submit}
        </Button>
        {extra}
      </div>
    </form>
  )
}

/** The owner's goal: its condition, how it stands, and Replace and Clear goal
 * in its menu, or once it finished, its result with New goal and Dismiss. */
function GoalCard({ sessionId, state, goal, disabled, act }: { sessionId: string; state: GoalState; goal: ActiveGoal; disabled: boolean; act: Act }) {
  const setGoal = useApp((app) => app.setGoal)
  const clearGoal = useApp((app) => app.clearGoal)
  const [draft, setDraft] = useState<{ number: number; condition: string } | null>(null)
  const editing = draft?.number === goal.number ? draft : null
  const finished = goal.phase === "finished"
  const lastCheck = lastCheckText(goal)
  const edit = () => setDraft({ number: goal.number, condition: finished ? "" : goal.condition })
  const clear = () => act(() => clearGoal(sessionId))
  return (
    <ListCard
      as="div"
      icon={TargetIcon}
      title={<span className="[overflow-wrap:anywhere]" data-testid="goal-condition">{goal.condition}</span>}
      data-testid="active-goal"
      data-phase={goal.phase ?? "unknown"}
      pills={
        <>
          <span aria-live="polite" className="inline-flex">
            <StatusPill size="sm" tone={goalTone(goal)} label={goalStatus(goal)} data-testid="goal-status" />
          </span>
          {state.autopilot.ownsGoal && <StatusPill size="sm" icon={BotIcon} label={SET_BY_AUTOPILOT} />}
        </>
      }
      meta={
        <span>
          {checksText(goal.evaluations)} · <time dateTime={new Date(goal.setAtMs).toISOString()}>{setAtText(goal.setAtMs, Date.now())}</time>
          {goal.phase === "idle" && ` · ${IDLE_HINT}`}
        </span>
      }
      menu={
        <ConfirmingMenu
          label={GOAL_ACTIONS}
          actions={(ask) =>
            finished
              ? [
                  { label: NEW_GOAL_LABEL, icon: PlusIcon, movesFocus: true, disabled, onSelect: edit },
                  { label: DISMISS_GOAL_LABEL, icon: XIcon, disabled, onSelect: clear },
                ]
              : [
                  { label: REPLACE_GOAL_LABEL, icon: PencilIcon, movesFocus: true, disabled, onSelect: edit },
                  { label: CLEAR_GOAL_LABEL, icon: CircleXIcon, destructive: true, movesFocus: true, disabled, onSelect: ask },
                ]
          }
          title={CLEAR_GOAL_TITLE}
          detail={CLEAR_GOAL_DETAIL}
          confirm={CLEAR_GOAL_LABEL}
          disabled={disabled}
          onConfirm={clear}
        />
      }
    >
      {lastCheck !== null && <p className="mt-1 text-xs [overflow-wrap:anywhere]" data-testid="goal-last-check">{lastCheck}</p>}
      {editing && (
        <div className="mt-2">
          <GoalForm
            condition={editing.condition}
            setCondition={(condition) => setDraft({ number: goal.number, condition })}
            submit={finished ? SET_GOAL_LABEL : REPLACE_GOAL_SUBMIT}
            disabled={disabled}
            autoFocus
            extra={
              <Button
                type="button"
                variant="ghost"
                size="lg"
                onClick={(event) => {
                  event.currentTarget.closest('[data-testid="active-goal"]')?.querySelector<HTMLElement>('[aria-haspopup="menu"]')?.focus()
                  setDraft(null)
                }}
              >
                {CANCEL_LABEL}
              </Button>
            }
            onSubmit={(condition) => act(() => setGoal(sessionId, condition))}
          />
        </div>
      )}
    </ListCard>
  )
}

/** Engage and Stop for a session that never reports whether autopilot is engaged, so either may apply. */
function AutopilotButtons({ sessionId, pursue, disabled, act }: { sessionId: string; pursue: string | null; disabled: boolean; act: Act }) {
  const engageAutopilot = useApp((state) => state.engageAutopilot)
  const stopAutopilot = useApp((state) => state.stopAutopilot)
  return (
    <div className="flex flex-wrap gap-2">
      <Button type="button" variant="outline" size="lg" disabled={disabled} onClick={() => act(() => engageAutopilot(sessionId, pursue ?? undefined))}>
        <BotIcon aria-hidden />
        {ENGAGE_AUTOPILOT}
      </Button>
      <Button
        type="button"
        variant="outline"
        size="lg"
        disabled={disabled}
        onClick={() =>
          act(async () => {
            await stopAutopilot(sessionId)
            return AUTOPILOT_STOPPED_TEXT
          })
        }
      >
        <SquareIcon aria-hidden />
        {STOP_AUTOPILOT}
      </Button>
    </div>
  )
}

/** Turns autopilot on or off. Turned on with no goal set, it pursues `pursue` when there is one. */
function AutopilotSwitch({ sessionId, engaged, pursue, disabled, act }: { sessionId: string; engaged: boolean; pursue: string | null; disabled: boolean; act: Act }) {
  const engageAutopilot = useApp((state) => state.engageAutopilot)
  const stopAutopilot = useApp((state) => state.stopAutopilot)
  return (
    <ListCard
      as="div"
      icon={BotIcon}
      title={AUTOPILOT_LABEL}
      meta={<span>{AUTOPILOT_HINT}{!engaged && pursue !== null && AUTOPILOT_SETS_GOAL}</span>}
      aside={
        <Toggle
          variant="outline"
          aria-label={AUTOPILOT_LABEL}
          pressed={engaged}
          disabled={disabled}
          onPressedChange={(on) =>
            act(
              on
                ? () => engageAutopilot(sessionId, pursue ?? undefined)
                : async () => {
                    await stopAutopilot(sessionId)
                    return AUTOPILOT_STOPPED_TEXT
                  }
            )
          }
          className="gap-1.5 data-[state=on]:border-emerald-500/30 data-[state=on]:bg-emerald-500/10 data-[state=on]:text-emerald-700 dark:data-[state=on]:text-emerald-400"
        >
          {engaged ? <PowerIcon aria-hidden /> : <PowerOffIcon aria-hidden />}
          <span data-testid="autopilot-state">{engaged ? AUTOPILOT_STATES.on : AUTOPILOT_STATES.off}</span>
        </Toggle>
      }
    />
  )
}

/** Goal and autopilot as the owner reports them under `goal/state`. Without
 * it, only what runtime events said while this page listened. */
function GoalControls({ sessionId, ready, goal, autopilot, synced }: { sessionId: string; ready: boolean; goal: boolean; autopilot: boolean; synced: boolean }) {
  const runtime = useApp((state) => controlsOf(state, sessionId).runtime)
  const reported = useApp((state) => controlsOf(state, sessionId).goalState)
  const setGoal = useApp((state) => state.setGoal)
  const clearGoal = useApp((state) => state.clearGoal)
  const [condition, setCondition] = useState("")
  const { said, pending, run } = useControl()
  const disabled = !ready || pending
  const act: Act = (request) => void run(request)
  const state = synced ? (reported ?? NO_GOAL_STATE) : null
  const shown = state?.goal ?? null
  const pursue = goal && shown === null && condition.trim() ? condition.trim() : null
  return (
    <ControlSection icon={goal ? TargetIcon : BotIcon} title={goal ? GOAL_LABEL : AUTOPILOT_LABEL}>
      {state === null && runtime.goal !== null && <p className="text-xs text-muted-foreground">{runtime.goal}</p>}
      {goal && state !== null && shown !== null && <GoalCard sessionId={sessionId} state={state} goal={shown} disabled={disabled} act={act} />}
      {goal && shown === null && (
        <GoalForm
          condition={condition}
          setCondition={setCondition}
          submit={SET_GOAL_LABEL}
          disabled={disabled}
          extra={
            state === null && (
              <Button type="button" variant="outline" size="lg" disabled={disabled} onClick={() => act(() => clearGoal(sessionId))}>
                <CircleXIcon aria-hidden />
                {CLEAR_GOAL_LABEL}
              </Button>
            )
          }
          onSubmit={(text) => act(() => setGoal(sessionId, text))}
        />
      )}
      {autopilot &&
        (state === null ? (
          <AutopilotButtons sessionId={sessionId} pursue={pursue} disabled={disabled} act={act} />
        ) : (
          <AutopilotSwitch sessionId={sessionId} engaged={state.autopilot.engaged} pursue={pursue} disabled={disabled} act={act} />
        ))}
      <SaidLine said={said} />
    </ControlSection>
  )
}

function WorkflowRow({
  sessionId,
  workflow,
  act,
  disabled,
}: {
  sessionId: string
  workflow: WorkflowRun
  act: (request: () => Promise<ControlResult>) => void
  disabled: boolean
}) {
  const workflowControl = useApp((state) => state.workflowControl)
  const actions = runActions(workflow)
  return (
    <ListCard
      icon={WorkflowIcon}
      title={workflow.display_name}
      data-testid="workflow-run"
      pills={<StatusPill size="sm" tone={stateTone(workflow.status)} label={workflow.status} />}
      menu={
        actions.cancel && (
          <ConfirmingMenu
            label={`Actions for ${workflow.display_name}`}
            actions={(ask) => [{ label: RUN_ACTION_LABELS.cancel, icon: BanIcon, destructive: true, movesFocus: true, disabled, onSelect: ask }]}
            title={`Cancel ${workflow.display_name}?`}
            detail="This stops the current run."
            confirm={CANCEL_RUN}
            disabled={disabled}
            onConfirm={() => act(() => workflowControl(sessionId, { action: "cancel", runId: workflow.run_id }))}
          />
        )
      }
    >
      {workflow.pause_message && <Notice tone="warning">{workflow.pause_message}</Notice>}
      {workflow.error && <Notice tone="danger">{workflow.error}</Notice>}
      {(actions.resume || actions.ack) && (
        <div className="flex flex-wrap gap-1.5 pt-1">
          {actions.resume && (
            <Button type="button" variant="outline" size="sm" disabled={disabled} onClick={() => act(() => workflowControl(sessionId, { action: "resume", runId: workflow.run_id }))}>
              <PlayIcon aria-hidden />
              {RUN_ACTION_LABELS.resume}
            </Button>
          )}
          {actions.ack && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={disabled}
              onClick={() => act(() => workflowControl(sessionId, { action: "ack", runId: workflow.run_id, revision: workflow.revision }))}
            >
              <CheckCheckIcon aria-hidden />
              {RUN_ACTION_LABELS.ack}
            </Button>
          )}
        </div>
      )}
    </ListCard>
  )
}

function WorkflowControls({ sessionId, ready }: { sessionId: string; ready: boolean }) {
  const workflowControl = useApp((state) => state.workflowControl)
  const live = useApp((state) => controlsOf(state, sessionId).runtime.workflows)
  const [catalog, setCatalog] = useState<WorkflowEntry[] | null>(null)
  const [listed, setListed] = useState<WorkflowRun[]>([])
  const [chosen, setChosen] = useState("")
  const { said, pending, run } = useControl()
  const refresh = useCallback(
    () =>
      run(async () => {
        const [entries, runs] = await Promise.all([
          workflowControl(sessionId, { action: "list" }),
          workflowControl(sessionId, { action: "status" }),
        ])
        setCatalog(workflowCatalog(entries))
        setListed(workflowRuns(runs))
        return null
      }),
    [run, sessionId, workflowControl]
  )
  useEffect(() => {
    if (ready) void refresh()
  }, [ready, refresh])
  function act(request: () => Promise<ControlResult>, done: string | null = null) {
    void run(async () => {
      const answered = workflowRuns(await request())
      setListed((runs) => mergedRuns(runs, Object.fromEntries(answered.map((entry) => [entry.run_id, entry]))))
      return done
    })
  }
  const runs = mergedRuns(listed, live)
  const name = chosen || catalog?.[0]?.name || ""
  return (
    <ControlSection icon={WorkflowIcon} title={WORKFLOWS_LABEL} action={
      <Button type="button" variant="ghost" size="icon-sm" className="pointer-coarse:size-11" aria-label="Refresh" disabled={!ready || pending} onClick={() => void refresh()}>
        <RefreshCwIcon aria-hidden />
      </Button>
    }>
      {catalog !== null && catalog.length > 0 && (
        <div className="flex flex-wrap gap-2">
          <select className={`${SELECT_STYLE} basis-48`} aria-label="Workflow" value={name} onChange={(event) => setChosen(event.target.value)}>
            {catalog.map((entry) => (
              <option key={entry.name} value={entry.name} title={entry.description}>
                {workflowEntryLabel(entry)}
              </option>
            ))}
          </select>
          <Button type="button" size="lg" disabled={!ready || pending || !name} onClick={() => act(() => workflowControl(sessionId, { action: "start", name }), WORKFLOW_STARTED_TEXT)}>
            <PlayIcon aria-hidden />
            Start
          </Button>
        </div>
      )}
      {catalog?.length === 0 && runs.length === 0 && <EmptyState compact>{NO_WORKFLOWS}</EmptyState>}
      <SaidLine said={said} />
      {runs.length > 0 && (
        <ul className="flex flex-col gap-1.5">
          {runs.map((entry) => (
            <WorkflowRow key={entry.run_id} sessionId={sessionId} workflow={entry} act={act} disabled={!ready || pending} />
          ))}
        </ul>
      )}
    </ControlSection>
  )
}

function AutomationControls({ sessionId, ready }: { sessionId: string; ready: boolean }) {
  const automationControl = useApp((state) => state.automationControl)
  const sawFailures = useApp((state) => state.sawAutomationFailures)
  const unseen = useApp((state) => unseenFailures(controlsOf(state, sessionId).automations))
  useEffect(() => {
    if (unseen > 0) sawFailures(sessionId)
  }, [unseen, sawFailures, sessionId])
  const [entries, setEntries] = useState<AutomationEntry[] | null>(null)
  const { said, pending, run } = useControl()
  const list = useCallback(async () => {
    setEntries(automationList(await automationControl(sessionId, { action: "list" })))
    return null
  }, [automationControl, sessionId])
  useEffect(() => {
    if (ready) void run(list)
  }, [ready, run, list])
  function act(request: Parameters<typeof automationControl>[1], done: string | null = null) {
    void run(async () => {
      await automationControl(sessionId, request)
      await list()
      return done
    })
  }
  const disabled = !ready || pending
  return (
    <ControlSection icon={ZapIcon} title={AUTOMATIONS_LABEL} action={
      Boolean(entries?.length) && (
        <RowMenu label="Automation actions" actions={[
          { label: PAUSE_ALL_LABEL, icon: PauseIcon, disabled, onSelect: () => act({ action: "pause" }, AUTOMATIONS_PAUSED_TEXT) },
          { label: RESUME_ALL_LABEL, icon: PlayIcon, disabled, onSelect: () => act({ action: "resume" }, AUTOMATIONS_RESUMED_TEXT) },
        ]} />
      )
    }>
      <SaidLine said={said} />
      {entries?.length === 0 && <EmptyState compact>{NO_AUTOMATIONS}</EmptyState>}
      {entries !== null && entries.length > 0 && (
        <ul className="flex flex-col gap-1.5">
          {entries.map((entry) => (
            <ListCard key={entry.name} icon={ZapIcon} title={entry.name} data-testid="automation"
              meta={<span className="min-w-0 break-words">{entry.description}</span>}
              pills={<StatusPill size="sm" tone={entry.armed === null ? "muted" : "ok"} label={entry.armed === null ? AUTOMATION_STATES.off : AUTOMATION_STATES.armed} />}
              menu={<RowMenu label={`Actions for ${entry.name}`} actions={[{
                label: entry.armed === null ? ARM_LABEL : DISARM_LABEL, icon: entry.armed === null ? PowerIcon : PowerOffIcon, disabled,
                onSelect: () => act({ action: entry.armed === null ? "arm" : "disarm", name: entry.name }),
              }]} />}
            />
          ))}
        </ul>
      )}
    </ControlSection>
  )
}

function DensityControl({ sessionId }: { sessionId: string }) {
  const density = useDensity(sessionId)
  return (
    <ControlSection icon={Rows3Icon} title={DENSITY_GROUP}>
      <ToggleGroup
        type="single"
        role="radiogroup"
        aria-label={DENSITY_GROUP}
        variant="outline"
        spacing={0}
        value={density}
        onValueChange={(value) => {
          const chosen = DENSITIES.find((choice) => choice === value)
          if (chosen) setDensity(sessionId, chosen)
        }}
      >
        {DENSITIES.map((choice) => (
          <ToggleGroupItem key={choice} value={choice} className="h-9 px-4 text-muted-foreground data-[state=on]:bg-foreground/15 data-[state=on]:text-foreground">
            {DENSITY_LABELS[choice]}
          </ToggleGroupItem>
        ))}
      </ToggleGroup>
      <p className="text-xs text-muted-foreground">{DENSITY_NOTES[density]}</p>
    </ControlSection>
  )
}

function Unrevert({ sessionId, ready }: { sessionId: string; ready: boolean }) {
  const unrevert = useApp((state) => state.unrevert)
  const { said, pending, run } = useControl()
  return (
    <ControlSection icon={HistoryIcon} title="Revert">
      <Button type="button" variant="outline" size="lg" className="self-start" disabled={!ready || pending} onClick={() => void run(() => unrevert(sessionId))}>
        <Undo2Icon aria-hidden />
        {UNDO_REVERT_LABEL}
      </Button>
      <SaidLine said={said} />
    </ControlSection>
  )
}

/** The native controls a shared session lists, beside the conversation: a
 * drawer, or a sheet over the bottom on a phone. A retry's wait leads, and how
 * this browser draws the session comes last. */
export default function ControlsPanel({ sessionId, section, close }: { sessionId: string; section?: ControlsSection; close: () => void }) {
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const ready = useApp((state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready")
  const retrying = useApp((state) => controlsOf(state, sessionId).runtime.retry !== null)
  const pendingRevert = useApp((state) => controlsOf(state, sessionId).pendingRevert)
  const panel = useRef<HTMLElement>(null)
  useClickOutside(panel, close, () => Boolean(panel.current?.querySelector('[aria-haspopup="menu"][aria-expanded="true"], [data-confirming]')))
  useEffect(hideKeyboard, [])
  useEffect(() => {
    if (section !== undefined) panel.current?.querySelector(`section[aria-label="${SECTION_TITLES[section]}"]`)?.scrollIntoView({ block: "start" })
  }, [section])
  const has = (feature: string) => features.includes(feature)
  return (
    <SidePanel
      ref={panel}
      data-testid="controls-panel"
      icon={SlidersHorizontalIcon}
      title="Session controls"
      description={CONTROLS_DETAIL}
      closeLabel="Close session controls"
      onClose={close}
    >
      <SidePanelBody data-testid="controls-body">
        {has(RETRY_NOW_FEATURE) && retrying && (
          <div className="px-4 pb-3">
            <RetryNow sessionId={sessionId} ready={ready} />
          </div>
        )}
        {(has(GOAL_FEATURE) || has(AUTOPILOT_FEATURE)) && (
          <GoalControls sessionId={sessionId} ready={ready} goal={has(GOAL_FEATURE)} autopilot={has(AUTOPILOT_FEATURE)} synced={has(GOAL_STATE_FEATURE)} />
        )}
        {has(LIVE_SWITCH_FEATURE) && (
          <ControlSection icon={CpuIcon} title="Model and effort">
            <LiveSwitch sessionId={sessionId} ready={ready} />
          </ControlSection>
        )}
        {has(WORKFLOW_FEATURE) && <WorkflowControls sessionId={sessionId} ready={ready} />}
        {has(AUTOMATION_FEATURE) && <AutomationControls sessionId={sessionId} ready={ready} />}
        {has(UNREVERT_FEATURE) && (!has(REVERT_AT_FEATURE) || pendingRevert) && <Unrevert sessionId={sessionId} ready={ready} />}
        <DensityControl sessionId={sessionId} />
      </SidePanelBody>
    </SidePanel>
  )
}
