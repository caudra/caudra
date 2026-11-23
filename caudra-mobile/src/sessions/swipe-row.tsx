import { useMemo, useRef, type ReactNode } from "react"
import { Animated, PanResponder, Text, View } from "react-native"
import type { LucideIcon } from "lucide-react-native"
import { useReducedMotion } from "react-native-reanimated"

import { Icon } from "~/ui/icon"
import { MotionView, ROW_MOTION } from "~/ui/motion"

/** How far a row moves before letting go acts. */
export const SWIPE_DISTANCE = 96
/** How far a finger moves sideways before the row, not the list, takes it. */
const SWIPE_SLOP = 12

export interface SwipeAction {
  label: string
  icon: LucideIcon
  run: () => void
}

/** A row that a swipe to the left or the right acts on, showing beneath it
 * what the swipe does. Screen readers reach the same actions through the
 * row's own accessibility actions. */
export function SwipeRow({ left, right, children }: { left: SwipeAction; right: SwipeAction; children: ReactNode }) {
  const offset = useRef(new Animated.Value(0)).current
  const reduceMotion = useReducedMotion()
  const actions = useRef({ left, right })
  actions.current = { left, right }
  const responder = useMemo(() => {
    const settle = () => reduceMotion ? offset.setValue(0) : Animated.spring(offset, { toValue: 0, useNativeDriver: false }).start()
    return PanResponder.create({
      onMoveShouldSetPanResponder: (_, { dx, dy }) => Math.abs(dx) > SWIPE_SLOP && Math.abs(dx) > 2 * Math.abs(dy),
      onPanResponderMove: Animated.event([null, { dx: offset }], { useNativeDriver: false }),
      onPanResponderRelease: (_, { dx }) => {
        settle()
        if (dx <= -SWIPE_DISTANCE) actions.current.left.run()
        else if (dx >= SWIPE_DISTANCE) actions.current.right.run()
      },
      onPanResponderTerminate: settle,
    })
  }, [offset, reduceMotion])

  return (
    <MotionView {...ROW_MOTION}>
      <View className="absolute inset-0 flex-row items-center justify-between bg-muted px-4" importantForAccessibility="no-hide-descendants">
        <View className="flex-row items-center gap-2">
          <Icon icon={right.icon} size="sm" className="text-muted-foreground" />
          <Text className="text-sm text-muted-foreground">{right.label}</Text>
        </View>
        <View className="flex-row items-center gap-2">
          <Text className="text-sm text-muted-foreground">{left.label}</Text>
          <Icon icon={left.icon} size="sm" className="text-muted-foreground" />
        </View>
      </View>
      <Animated.View className="bg-background" style={{ transform: [{ translateX: offset }] }} {...responder.panHandlers}>
        {children}
      </Animated.View>
    </MotionView>
  )
}
