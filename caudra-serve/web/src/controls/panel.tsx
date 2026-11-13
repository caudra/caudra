import { XIcon } from "lucide-react"
import { useCallback, useEffect, useId, useRef, useState } from "react"

import {
  AUTOMATION_FEATURE,
  AUTOPILOT_FEATURE,
  GOAL_FEATURE,
  LIVE_SWITCH_FEATURE,
  RETRY_NOW_FEATURE,
  UNREVERT_FEATURE,
  WORKFLOW_FEATURE,
  automationList,
  workflowCatalog,
  workflowRuns,
  type AutomationEntry,
  type ControlResult,
  type WorkflowEntry,
  type WorkflowRun,
} from "@/acp/controls"
import { DENSITIES, DENSITY_GROUP, DENSITY_LABELS, DENSITY_NOTES, setDensity, useDensity } from "@/chat/density"
import { mergedRuns, runActions } from "@/controls/model"
import { ControlSection, LiveSwitch, RetryNow, SaidLine, SELECT_STYLE, useControl } from "@/controls/parts"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group"
import { useClickOutside } from "@/hooks/use-click-outside"
import { usePhoneLayout } from "@/hooks/use-mobile"
import { hideKeyboard } from "@/lib/soft-keyboard"
import { chatOpenFor, controlsOf, sessionFeatures, useApp } from "@/store"

export const AUTOPILOT_STOPPED_TEXT = "Autopilot stopped."
export const WORKFLOW_STARTED_TEXT = "Workflow started."
export const AUTOMATIONS_PAUSED_TEXT = "Automations paused."
export const AUTOMATIONS_RESUMED_TEXT = "Automations resumed."
const AUTOPILOT_ON = "Autopilot is on."

function GoalControls({ sessionId, ready, goal, autopilot }: { sessionId: string; ready: boolean; goal: boolean; autopilot: boolean }) {
  const runtime = useApp((state) => controlsOf(state, sessionId).runtime)
  const setGoal = useApp((state) => state.setGoal)
  const clearGoal = useApp((state) => state.clearGoal)
  const engageAutopilot = useApp((state) => state.engageAutopilot)
  const stopAutopilot = useApp((state) => state.stopAutopilot)
  const [condition, setCondition] = useState("")
  const { said, pending, run } = useControl()
  const text = condition.trim()
  const disabled = !ready || pending
  return (
    <ControlSection title={goal ? "Goal" : "Autopilot"}>
      {runtime.goal !== null && <p className="text-xs text-muted-foreground">{runtime.goal}</p>}
      {runtime.autopilot && <p className="text-xs text-muted-foreground">{AUTOPILOT_ON}</p>}
      {goal && (
        <Input
          value={condition}
          onChange={(event) => setCondition(event.target.value)}
          aria-label="Goal condition"
          placeholder="What counts as done"
          className="text-base md:text-sm"
        />
      )}
      <div className="flex flex-wrap gap-2">
        {goal && (
          <>
            <Button type="button" className="min-h-11" disabled={disabled || !text} onClick={() => void run(() => setGoal(sessionId, text))}>
              Set goal
            </Button>
            <Button type="button" variant="outline" className="min-h-11" disabled={disabled} onClick={() => void run(() => clearGoal(sessionId))}>
              Clear goal
            </Button>
          </>
        )}
        {autopilot && (
          <>
            <Button
              type="button"
              variant="outline"
              className="min-h-11"
              disabled={disabled}
              onClick={() => void run(() => engageAutopilot(sessionId, text || undefined))}
            >
              Engage autopilot
            </Button>
            <Button
              type="button"
              variant="outline"
              className="min-h-11"
              disabled={disabled}
              onClick={() =>
                void run(async () => {
                  await stopAutopilot(sessionId)
                  return AUTOPILOT_STOPPED_TEXT
                })
              }
            >
              Stop autopilot
            </Button>
          </>
        )}
      </div>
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
    <li className="flex flex-col gap-1 rounded-lg border p-2" data-testid="workflow-run">
      <div className="flex min-w-0 items-center gap-2">
        <p className="min-w-0 flex-1 truncate text-sm">{workflow.display_name}</p>
        <Badge variant="secondary">{workflow.status}</Badge>
      </div>
      {workflow.pause_message && <p className="text-xs">{workflow.pause_message}</p>}
      {workflow.error && <p className="text-xs text-destructive">{workflow.error}</p>}
      <div className="flex flex-wrap gap-1">
        {actions.cancel && (
          <Button type="button" variant="ghost" size="sm" className="min-h-11" disabled={disabled} onClick={() => act(() => workflowControl(sessionId, { action: "cancel", runId: workflow.run_id }))}>
            Cancel
          </Button>
        )}
        {actions.resume && (
          <Button type="button" variant="ghost" size="sm" className="min-h-11" disabled={disabled} onClick={() => act(() => workflowControl(sessionId, { action: "resume", runId: workflow.run_id }))}>
            Resume
          </Button>
        )}
        {actions.ack && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="min-h-11"
            disabled={disabled}
            onClick={() => act(() => workflowControl(sessionId, { action: "ack", runId: workflow.run_id, revision: workflow.revision }))}
          >
            Acknowledge
          </Button>
        )}
      </div>
    </li>
  )
}

function WorkflowControls({ sessionId, ready }: { sessionId: string; ready: boolean }) {
  const workflowControl = useApp((state) => state.workflowControl)
  const live = useApp((state) => controlsOf(state, sessionId).runtime.workflows)
  const [catalog, setCatalog] = useState<WorkflowEntry[]>([])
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
  const name = chosen || catalog[0]?.name || ""
  return (
    <ControlSection title="Workflows">
      <div className="flex flex-wrap gap-2">
        <select className={SELECT_STYLE} aria-label="Workflow" value={name} onChange={(event) => setChosen(event.target.value)}>
          {catalog.map((entry) => (
            <option key={entry.name} value={entry.name} title={entry.description}>
              {entry.name}
              {entry.trusted ? "" : " (not trusted)"}
            </option>
          ))}
        </select>
        <Button type="button" className="min-h-11" disabled={!ready || pending || !name} onClick={() => act(() => workflowControl(sessionId, { action: "start", name }), WORKFLOW_STARTED_TEXT)}>
          Start
        </Button>
        <Button type="button" variant="ghost" className="min-h-11" disabled={!ready || pending} onClick={() => void refresh()}>
          Refresh
        </Button>
      </div>
      <SaidLine said={said} />
      {runs.length > 0 && (
        <ol className="flex flex-col gap-1">
          {runs.map((entry) => (
            <WorkflowRow key={entry.run_id} sessionId={sessionId} workflow={entry} act={act} disabled={!ready || pending} />
          ))}
        </ol>
      )}
    </ControlSection>
  )
}

function AutomationControls({ sessionId, ready }: { sessionId: string; ready: boolean }) {
  const automationControl = useApp((state) => state.automationControl)
  const [entries, setEntries] = useState<AutomationEntry[]>([])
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
    <ControlSection title="Automations">
      <div className="flex flex-wrap gap-2">
        <Button type="button" variant="outline" className="min-h-11" disabled={disabled} onClick={() => act({ action: "pause" }, AUTOMATIONS_PAUSED_TEXT)}>
          Pause all
        </Button>
        <Button type="button" variant="outline" className="min-h-11" disabled={disabled} onClick={() => act({ action: "resume" }, AUTOMATIONS_RESUMED_TEXT)}>
          Resume all
        </Button>
      </div>
      <SaidLine said={said} />
      {entries.length > 0 && (
        <ul className="flex flex-col gap-1">
          {entries.map((entry) => (
            <li key={entry.name} className="flex min-w-0 items-center gap-2 rounded-lg border p-2" data-testid="automation">
              <div className="min-w-0 flex-1">
                <p className="truncate text-sm">{entry.name}</p>
                <p className="truncate text-xs text-muted-foreground">{entry.description}</p>
              </div>
              {entry.armed === null ? (
                <Button type="button" variant="ghost" size="sm" className="min-h-11" disabled={disabled} onClick={() => act({ action: "arm", name: entry.name })}>
                  Arm
                </Button>
              ) : (
                <Button type="button" variant="ghost" size="sm" className="min-h-11" disabled={disabled} onClick={() => act({ action: "disarm", name: entry.name })}>
                  Disarm
                </Button>
              )}
            </li>
          ))}
        </ul>
      )}
    </ControlSection>
  )
}

function DensityControl({ sessionId }: { sessionId: string }) {
  const density = useDensity(sessionId)
  return (
    <ControlSection title={DENSITY_GROUP}>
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
          <ToggleGroupItem key={choice} value={choice} className="min-h-11 px-4 text-muted-foreground md:min-h-9 data-[state=on]:bg-foreground/15 data-[state=on]:text-foreground">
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
    <ControlSection title="Revert">
      <Button type="button" variant="outline" className="min-h-11 self-start" disabled={!ready || pending} onClick={() => void run(() => unrevert(sessionId))}>
        Undo the last revert
      </Button>
      <SaidLine said={said} />
    </ControlSection>
  )
}

/** The native controls a shared session lists, beside the conversation: a
 * drawer, or a sheet over the bottom on a phone. */
export default function ControlsPanel({ sessionId, close }: { sessionId: string; close: () => void }) {
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const ready = useApp((state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready")
  const retrying = useApp((state) => controlsOf(state, sessionId).runtime.retry !== null)
  const phone = usePhoneLayout()
  const titleId = useId()
  const panel = useRef<HTMLElement>(null)
  useClickOutside(panel, close)
  useEffect(hideKeyboard, [])
  const has = (feature: string) => features.includes(feature)
  return (
    <aside
      ref={panel}
      role="dialog"
      aria-modal="false"
      aria-labelledby={titleId}
      data-testid="controls-panel"
      className={`fixed z-40 flex flex-col bg-popover text-sm text-popover-foreground shadow-lg duration-200 animate-in fade-in-0 ${
        phone
          ? "bottom-sheet inset-x-0 rounded-t-xl border-t pb-[env(safe-area-inset-bottom)] slide-in-from-bottom-10"
          : "inset-y-0 right-0 w-full max-w-lg border-l slide-in-from-right-10"
      }`}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.stopPropagation()
          close()
        }
      }}
    >
      <header className="flex shrink-0 items-start gap-2 p-4">
        <div className="min-w-0 flex-1">
          <h2 id={titleId} className="font-medium">
            Session controls
          </h2>
          <p className="text-xs text-muted-foreground">Shows how this browser draws the session, and the controls the session supports.</p>
        </div>
        <Button variant="ghost" size="icon" className="size-11 shrink-0" aria-label="Close session controls" onClick={close}>
          <XIcon />
        </Button>
      </header>
      <div className="min-h-0 flex-1 overflow-y-auto" data-testid="controls-body">
        <DensityControl sessionId={sessionId} />
        {(has(GOAL_FEATURE) || has(AUTOPILOT_FEATURE)) && (
          <GoalControls sessionId={sessionId} ready={ready} goal={has(GOAL_FEATURE)} autopilot={has(AUTOPILOT_FEATURE)} />
        )}
        {has(WORKFLOW_FEATURE) && <WorkflowControls sessionId={sessionId} ready={ready} />}
        {has(AUTOMATION_FEATURE) && <AutomationControls sessionId={sessionId} ready={ready} />}
        {has(LIVE_SWITCH_FEATURE) && (
          <ControlSection title="Model and effort">
            <LiveSwitch sessionId={sessionId} ready={ready} />
          </ControlSection>
        )}
        {has(RETRY_NOW_FEATURE) && retrying && (
          <ControlSection title="Retry">
            <RetryNow sessionId={sessionId} ready={ready} />
          </ControlSection>
        )}
        {has(UNREVERT_FEATURE) && <Unrevert sessionId={sessionId} ready={ready} />}
      </div>
    </aside>
  )
}
