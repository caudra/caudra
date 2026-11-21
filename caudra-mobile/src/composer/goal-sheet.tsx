import { useState, type ReactNode } from "react"
import { Pressable, Text, TextInput, View } from "react-native"

import { NO_GOAL_STATE, type ActiveGoal, type GoalState } from "@/acp/controls"
import {
  AUTOPILOT_HINT,
  AUTOPILOT_LABEL,
  AUTOPILOT_SETS_GOAL,
  AUTOPILOT_STATES,
  AUTOPILOT_STOPPED_TEXT,
  CANCEL_LABEL,
  CLEAR_GOAL_LABEL,
  DISMISS_GOAL_LABEL,
  ENGAGE_AUTOPILOT,
  GOAL_CONDITION_LABEL,
  GOAL_LABEL,
  GOAL_PLACEHOLDER,
  IDLE_HINT,
  NEW_GOAL_LABEL,
  REPLACE_GOAL_LABEL,
  REPLACE_GOAL_SUBMIT,
  SET_BY_AUTOPILOT,
  SET_GOAL_LABEL,
  STOP_AUTOPILOT,
  checksText,
  goalStatus,
  lastCheckText,
} from "@/controls/model"
import { useControl } from "@/headless/use-control"
import { controlsOf, useApp } from "@/store"
import { BottomSheet, Buttons, SaidLine, SheetButton, SheetTitle } from "~/asks/controls"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

type Act = (request: () => Promise<string | null>) => void

function GoalForm({ condition, setCondition, submit, disabled, extra, onSubmit }: {
  condition: string
  setCondition: (condition: string) => void
  submit: string
  disabled: boolean
  extra?: ReactNode
  onSubmit: (condition: string) => void
}) {
  const text = condition.trim()
  return (
    <View className="gap-2">
      <TextInput
        testID="goal-condition-input"
        placeholderTextColorClassName="accent-muted-foreground"
        accessibilityLabel={GOAL_CONDITION_LABEL}
        placeholder={GOAL_PLACEHOLDER}
        value={condition}
        onChangeText={setCondition}
        onSubmitEditing={() => text && !disabled && onSubmit(text)}
        className="min-h-11 rounded-md border border-border px-3 py-2 text-base text-foreground"
      />
      <Buttons>
        <SheetButton testID="goal-submit" label={submit} tone="primary" disabled={disabled || !text} onPress={() => onSubmit(text)} />
        {extra}
      </Buttons>
    </View>
  )
}

/** The owner's goal: how it stands, and Replace and Clear goal, or once it
 * finished, its result with New goal and Dismiss. */
function GoalCard({ state, goal }: { state: GoalState; goal: ActiveGoal }) {
  const lastCheck = lastCheckText(goal)
  return (
    <View testID="active-goal" className="gap-2 rounded-lg border border-border p-3">
      <Text testID="goal-status" accessibilityLiveRegion="polite" className="text-xs font-medium text-foreground">
        {[goalStatus(goal), state.autopilot.ownsGoal && SET_BY_AUTOPILOT].filter(Boolean).join(" · ")}
      </Text>
      <Text testID="goal-condition" className="text-sm font-medium text-foreground">{goal.condition}</Text>
      <Text className="text-xs text-muted-foreground">{checksText(goal.evaluations)}</Text>
      {goal.phase === "idle" && <Text className="text-xs text-muted-foreground">{IDLE_HINT}</Text>}
      {lastCheck !== null && <Text className="text-xs text-foreground">{lastCheck}</Text>}
    </View>
  )
}

function GoalActions({ sessionId, goal, disabled, act }: { sessionId: string; goal: ActiveGoal; disabled: boolean; act: Act }) {
  const setGoal = useApp((app) => app.setGoal)
  const clearGoal = useApp((app) => app.clearGoal)
  const [editing, setEditing] = useState<string | null>(null)
  const finished = goal.phase === "finished"
  return editing !== null ? (
    <GoalForm
      condition={editing}
      setCondition={setEditing}
      submit={finished ? SET_GOAL_LABEL : REPLACE_GOAL_SUBMIT}
      disabled={disabled}
      extra={<SheetButton label={CANCEL_LABEL} tone="ghost" onPress={() => setEditing(null)} />}
      onSubmit={(condition) => act(() => setGoal(sessionId, condition))}
    />
  ) : (
    <Buttons>
      <SheetButton label={finished ? NEW_GOAL_LABEL : REPLACE_GOAL_LABEL} disabled={disabled} onPress={() => setEditing(finished ? "" : goal.condition)} />
      <SheetButton label={finished ? DISMISS_GOAL_LABEL : CLEAR_GOAL_LABEL} disabled={disabled} onPress={() => act(() => clearGoal(sessionId))} />
    </Buttons>
  )
}

/** Turns autopilot on or off. Turned on with no goal set, it pursues `pursue` when there is one. */
function AutopilotSwitch({ engaged, pursue, disabled, engage, stop }: { engaged: boolean; pursue: string | null; disabled: boolean; engage: () => void; stop: () => void }) {
  const state = engaged ? AUTOPILOT_STATES.on : AUTOPILOT_STATES.off
  return (
    <View className="gap-1">
      <Pressable
        testID="autopilot-switch"
        accessibilityRole="switch"
        accessibilityLabel={AUTOPILOT_LABEL}
        accessibilityState={{ checked: engaged, disabled }}
        disabled={disabled}
        onPress={engaged ? stop : engage}
        className={`min-h-11 flex-row items-center gap-2 self-start rounded-md border border-border px-3 ${engaged ? "bg-accent" : ""} ${disabled ? "opacity-50" : ""}`}
      >
        <Icon icon={icons.autopilot} />
        <Text className="text-sm font-medium text-foreground">{AUTOPILOT_LABEL}</Text>
        <Text testID="autopilot-state" className="text-sm text-muted-foreground">{state}</Text>
      </Pressable>
      {!engaged && <Text className="text-xs text-muted-foreground">{AUTOPILOT_HINT}{pursue !== null && AUTOPILOT_SETS_GOAL}</Text>}
    </View>
  )
}

/** Goal and autopilot as the owner reports them under `goal/state`. Without
 * it, only what runtime events said while the app listened. */
export function GoalSheet({ sessionId, ready, goal, autopilot, synced, onClose }: {
  sessionId: string
  ready: boolean
  goal: boolean
  autopilot: boolean
  synced: boolean
  onClose: () => void
}) {
  const runtime = useApp((state) => controlsOf(state, sessionId).runtime)
  const reported = useApp((state) => controlsOf(state, sessionId).goalState)
  const setGoal = useApp((state) => state.setGoal)
  const clearGoal = useApp((state) => state.clearGoal)
  const engageAutopilot = useApp((state) => state.engageAutopilot)
  const stopAutopilot = useApp((state) => state.stopAutopilot)
  const [condition, setCondition] = useState("")
  const { said, pending, run } = useControl()
  const disabled = !ready || pending
  const act: Act = (request) => void run(request)
  const state = synced ? (reported ?? NO_GOAL_STATE) : null
  const shown = state?.goal ?? null
  const pursue = goal && shown === null && condition.trim() ? condition.trim() : null
  const engage = () => act(() => engageAutopilot(sessionId, pursue ?? undefined))
  const stop = () =>
    act(async () => {
      await stopAutopilot(sessionId)
      return AUTOPILOT_STOPPED_TEXT
    })
  return (
    <BottomSheet testID="sheet-goal" visible onClose={onClose} header={<SheetTitle>{goal ? GOAL_LABEL : AUTOPILOT_LABEL}</SheetTitle>}
      footer={<>
        {goal && (shown ? <GoalActions key={shown.number} sessionId={sessionId} goal={shown} disabled={disabled} act={act} /> : (
          <GoalForm
            condition={condition}
            setCondition={setCondition}
            submit={SET_GOAL_LABEL}
            disabled={disabled}
            extra={state === null && <SheetButton label={CLEAR_GOAL_LABEL} disabled={disabled} onPress={() => act(() => clearGoal(sessionId))} />}
            onSubmit={(text) => act(() => setGoal(sessionId, text))}
          />
        ))}
        {autopilot && (state === null ? (
          <Buttons>
            <SheetButton label={ENGAGE_AUTOPILOT} disabled={disabled} onPress={engage} />
            <SheetButton label={STOP_AUTOPILOT} disabled={disabled} onPress={stop} />
          </Buttons>
        ) : (
          <AutopilotSwitch engaged={state.autopilot.engaged} pursue={pursue} disabled={disabled} engage={engage} stop={stop} />
        ))}
        <SaidLine said={said} />
      </>}>
      {state === null && runtime.goal !== null && <Text className="text-xs text-muted-foreground">{runtime.goal}</Text>}
      {goal && state !== null && shown !== null && <GoalCard state={state} goal={shown} />}
    </BottomSheet>
  )
}
