import type { LucideIcon } from "lucide-react-native"
import { useContext, useState } from "react"
import { Pressable, ScrollView, Text, View, type LayoutChangeEvent, type NativeScrollEvent, type NativeSyntheticEvent } from "react-native"
import Svg, { Defs, LinearGradient, Rect, Stop } from "react-native-svg"
import { useResolveClassNames } from "uniwind"

import { AUTOPILOT_FEATURE, GOAL_FEATURE, GOAL_STATE_FEATURE, NO_GOAL_STATE, type QUEUED_MODES } from "@/acp/controls"
import { BTW_FEATURE } from "@/acp/btw"
import { btwRunning } from "@/btw/reducer"
import { ANSWERING, SIDE_QUESTION } from "@/btw/words"
import { panelTitle, progressText, todosOf } from "@/chat/todos/model"
import type { ChatSession } from "@/chat/types"
import { EFFORT_OPTION, MODE_OPTION, MODEL_OPTION, PERMISSIONS_OPTION } from "@/acp/wire"
import { AUTOPILOT_LABEL, AUTOPILOT_STATES, choiceName, GOAL_LABEL, goalStatus, pendingMode, pendingModeText, pickerOptions, pursuedGoal, type SelectOption } from "@/controls/model"
import { sessionOn } from "@/nodes/routing"
import { controlsOf, modelsOf, sessionFeatures, useApp } from "@/store"
import { OpenSheet } from "~/chat/sheets"
import { GoalSheet } from "~/composer/goal-sheet"
import { OptionSheet } from "~/composer/option-sheet"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { UsageChip } from "~/usage/gauge"

const PICKER_ICONS: Record<string, LucideIcon> = {
  [MODEL_OPTION]: icons.model,
  [EFFORT_OPTION]: icons.effort,
  [PERMISSIONS_OPTION]: icons.permissionMode,
}
const PLAN: (typeof QUEUED_MODES)[number] = "plan"
const GOAL_SHEET = "goal"
const FADE_WIDTH_DP = 16
const SCROLL_EVENTS_MS = 32
const EDGE_SLACK_DP = 1

function iconOf(option: SelectOption): LucideIcon {
  if (option.id === MODE_OPTION) return option.currentValue === PLAN ? icons.plan : icons.build
  return PICKER_ICONS[option.id] ?? icons.settings
}

/** A fade over one end of the row, showing it scrolls on past that end. */
function EdgeFade({ side }: { side: "start" | "end" }) {
  const { color } = useResolveClassNames("text-background")
  const id = `toolbar-fade-${side}`
  const solid = side === "start" ? 0 : 1
  return (
    <View pointerEvents="none" className={`absolute inset-y-0 ${side === "start" ? "left-0" : "right-0"}`} style={{ width: FADE_WIDTH_DP }}>
      <Svg width="100%" height="100%">
        <Defs>
          <LinearGradient id={id} x1="0" y1="0" x2="1" y2="0">
            <Stop offset={0} stopColor={color} stopOpacity={1 - solid} />
            <Stop offset={1} stopColor={color} stopOpacity={solid} />
          </LinearGradient>
        </Defs>
        <Rect width="100%" height="100%" fill={`url(#${id})`} />
      </Svg>
    </View>
  )
}

export function ComposerToolbar({ session, ready, settings }: { session: ChatSession; ready: boolean; settings: boolean }) {
  const features = useApp((state) => sessionFeatures(state, session.id))
  const side = useApp(state => state.btwThreads[session.id])
  const openSide = useApp(state => state.setBtwOpen)
  const goalState = useApp((state) => controlsOf(state, session.id).goalState)
  const autopilotEvent = useApp((state) => controlsOf(state, session.id).runtime.autopilot)
  const catalog = useApp((state) => modelsOf(state, sessionOn(session.node, session.id)))
  const openSheet = useContext(OpenSheet)
  const [open, setOpen] = useState<string | null>(null)
  const [width, setWidth] = useState(0)
  const [scrolled, setScrolled] = useState(0)
  const [contentWidth, setContentWidth] = useState(0)
  const has = (feature: string) => settings && features.includes(feature)
  const goal = has(GOAL_FEATURE)
  const autopilot = has(AUTOPILOT_FEATURE)
  const synced = has(GOAL_STATE_FEATURE)
  const shownGoal = synced ? (goalState ?? NO_GOAL_STATE) : null
  const pursued = shownGoal && pursuedGoal(shownGoal)
  const engaged = shownGoal?.autopilot.engaged ?? autopilotEvent
  const options = settings ? pickerOptions(session.configOptions).sort((a, b) => Number(b.id === MODE_OPTION) - Number(a.id === MODE_OPTION)) : []
  const waiting = settings && pendingMode(session.configOptions, session.inForce)
  const goalText = pursued ? `${pursued.condition} · ${goalStatus(pursued)}` : GOAL_LABEL
  const close = () => setOpen(null)
  const openOption = options.find((option) => option.id === open)
  const todos = todosOf(session, null)
  const autopilotText = engaged === null ? AUTOPILOT_LABEL : `${AUTOPILOT_LABEL} ${engaged ? AUTOPILOT_STATES.on : AUTOPILOT_STATES.off}`

  return (
    <View testID="composer-toolbar" className="gap-1">
      <View className="flex-row items-center">
        <View className="min-w-0 flex-1" onLayout={(event: LayoutChangeEvent) => setWidth(event.nativeEvent.layout.width)}>
          <ScrollView
            testID="composer-settings"
            horizontal
            showsHorizontalScrollIndicator={false}
            keyboardShouldPersistTaps="handled"
            scrollEventThrottle={SCROLL_EVENTS_MS}
            onScroll={(event: NativeSyntheticEvent<NativeScrollEvent>) => setScrolled(event.nativeEvent.contentOffset.x)}
            onContentSizeChange={setContentWidth}
            contentContainerClassName="items-center gap-1"
            className="grow-0"
          >
            {options.map((option) => {
              const name = option.id === MODEL_OPTION ? (catalog?.models.find((entry) => entry.id === option.currentValue)?.name ?? choiceName(option)) : choiceName(option)
              return (
                <Pressable
                  key={option.id}
                  testID={`chip-${option.id}`}
                  accessibilityRole="button"
                  accessibilityLabel={`${option.name}: ${name}`}
                  accessibilityState={{ disabled: !ready }}
                  disabled={!ready}
                  onPress={() => setOpen(option.id)}
                  className={`min-h-11 max-w-52 flex-row items-center gap-1 rounded-xl px-2 ${ready ? "active:bg-accent" : "opacity-50"}`}
                >
                  <Icon icon={iconOf(option)} size="sm" className="text-muted-foreground" />
                  <Text numberOfLines={3} className="shrink text-xs font-medium text-foreground">{name}</Text>
                  <Icon icon={icons.down} size="sm" className="text-muted-foreground" />
                </Pressable>
              )
            })}
            {goal && (
              <IconButton
                testID="chip-goal"
                icon={icons.goal}
                label={pursued ? `${GOAL_LABEL}: ${goalText}` : GOAL_LABEL}
                chipLabel={goalText}
                disabled={!ready}
                onPress={() => setOpen(GOAL_SHEET)}
              />
            )}
            {autopilot && (
              <IconButton
                testID="chip-autopilot"
                icon={icons.autopilot}
                label={autopilotText}
                chipLabel={autopilotText}
                disabled={!ready}
                onPress={() => setOpen(GOAL_SHEET)}
              />
            )}
            {todos.length > 0 && (
              <IconButton testID="chip-todos" icon={icons.todos} label={panelTitle(todos, null)} chipLabel={progressText(todos)} onPress={() => openSheet({ kind: "todos" })} />
            )}
          </ScrollView>
          {scrolled > EDGE_SLACK_DP && <EdgeFade side="start" />}
          {width > 0 && scrolled + width < contentWidth - EDGE_SLACK_DP && <EdgeFade side="end" />}
        </View>
        {has(BTW_FEATURE) && <IconButton testID="side-question" icon={icons.question} label={side && btwRunning(side) ? `${SIDE_QUESTION}: ${ANSWERING}` : SIDE_QUESTION}
          disabled={!ready && !side} onPress={() => openSide(session.id)} />}
        <View className="max-w-[44%]"><UsageChip sessionId={session.id} /></View>
      </View>
      {waiting && <Text testID="mode-pending" className="px-1 text-xs text-muted-foreground">{pendingModeText(waiting)}</Text>}
      {openOption && <OptionSheet sessionId={session.id} option={openOption} ready={ready} onClose={close} />}
      {settings && open === GOAL_SHEET && <GoalSheet sessionId={session.id} ready={ready} goal={goal} autopilot={autopilot} synced={synced} onClose={close} />}
    </View>
  )
}
