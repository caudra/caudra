import { router } from "expo-router"
import { useState, type ReactNode } from "react"
import { Text, useWindowDimensions, View } from "react-native"
import { GestureDetector, GestureHandlerRootView, GestureStateManager, useManualGesture } from "react-native-gesture-handler"
import { useSharedValue } from "react-native-reanimated"
import { scheduleOnRN } from "react-native-worklets"

import { TERMINALS_ROUTE } from "~/navigation/routes"
import { Switcher, TERMINALS, type SwitcherTab } from "~/navigation/switcher"
import type { ServerConnection } from "~/servers/connection"
import { CurrentChat } from "~/sessions/session-row"
import { useKeyTap } from "~/terminal/use-terminal-keys"

const EDGE = 20
const VERTICAL = 28
const DRIFT = 16
const PULL = 48
const FEEDBACK_HEIGHT = 36

type Destination = SwitcherTab | typeof TERMINALS
type Stroke = { x: number; y: number; right: boolean; turn: number | null; destination: Destination | null; active: boolean }
type Props = {
  connection: ServerConnection
  sessionId?: string
  tab: SwitcherTab | null
  show: (tab: SwitcherTab | null) => void
  children: ReactNode
}

function ready(stroke: Stroke, x: number, y: number) {
  "worklet"
  const inward = stroke.right ? stroke.x - x : x - stroke.x
  const vertical = stroke.destination === "Projects" ? y - stroke.y : stroke.y - y
  return stroke.turn !== null && inward - stroke.turn >= PULL && vertical >= VERTICAL - DRIFT
}

export function EdgeNavigation({ connection, sessionId, tab, show, children }: Props) {
  const { width, height } = useWindowDimensions()
  const stroke = useSharedValue<Stroke | null>(null)
  const [hint, setHint] = useState<{ target: Destination; y: number } | null>(null)
  const tap = useKeyTap()
  const close = () => show(null)

  function feedback(target: Destination, y: number) {
    tap()
    setHint({ target, y })
  }

  function finish(target: Destination | null) {
    setHint(null)
    if (target === TERMINALS) router.push(TERMINALS_ROUTE)
    else if (target) show(target)
  }

  const gesture = useManualGesture({
    onTouchesDown(event) {
      "worklet"
      const { x, y } = event.changedTouches[0]
      if (event.numberOfTouches !== 1 || (x > EDGE && x < width - EDGE)) return GestureStateManager.fail(event.handlerTag)
      stroke.value = { x, y, right: x >= width - EDGE, turn: null, destination: null, active: false }
    },
    onTouchesMove(event) {
      "worklet"
      const start = stroke.value
      if (!start || event.numberOfTouches !== 1) return GestureStateManager.fail(event.handlerTag)
      const { x, y } = event.changedTouches[0]
      if (start.turn === null) {
        const dy = y - start.y
        if (Math.abs(x - start.x) > DRIFT || (start.right && dy > DRIFT)) return GestureStateManager.fail(event.handlerTag)
        if (Math.abs(dy) >= VERTICAL) {
          const destination = start.right ? "Terminals" : dy > 0 ? "Projects" : "Sessions"
          stroke.value = { ...start, turn: start.right ? start.x - x : x - start.x, destination }
        }
      } else if (start.destination && !start.active && ready(start, x, y)) {
        stroke.value = { ...start, active: true }
        GestureStateManager.activate(event.handlerTag)
        scheduleOnRN(feedback, start.destination, y)
      }
    },
    onTouchesUp(event) {
      "worklet"
      const start = stroke.value
      const { x, y } = event.changedTouches[0]
      if (start?.active && ready(start, x, y)) GestureStateManager.deactivate(event.handlerTag)
      else GestureStateManager.fail(event.handlerTag)
    },
    onFinalize(event) {
      "worklet"
      const start = stroke.value
      stroke.value = null
      if (start?.active) scheduleOnRN(finish, event.canceled ? null : start.destination)
    },
  })

  return <GestureHandlerRootView unstable_forceActive>
    <GestureDetector gesture={gesture}>
      <View className="flex-1" collapsable={false}>{children}</View>
    </GestureDetector>
    {hint && <View pointerEvents="none" testID="edge-hint" className="absolute justify-center rounded-full bg-foreground/85 px-3"
      style={{ height: FEEDBACK_HEIGHT, top: Math.max(0, Math.min(height - FEEDBACK_HEIGHT, hint.y - FEEDBACK_HEIGHT / 2)), [hint.target === TERMINALS ? "right" : "left"]: EDGE }}>
      <Text className="text-sm font-medium text-background">{hint.target}</Text>
    </View>}
    {tab && <CurrentChat value={sessionId ? { id: sessionId, resume: close } : null}>
      <Switcher connection={connection} tab={tab} onClose={close} />
    </CurrentChat>}
  </GestureHandlerRootView>
}
