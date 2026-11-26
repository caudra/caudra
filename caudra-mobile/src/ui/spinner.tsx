import { useEffect, type ReactNode } from "react"
import Animated, { cancelAnimation, Easing, useAnimatedStyle, useReducedMotion, useSharedValue, withRepeat, withTiming } from "react-native-reanimated"

const TURN_MS = 1000
const FULL_TURN = 360

/** Turns `children` round and round, still when the system asks for reduced motion. */
export function Spinning({ children }: { children: ReactNode }) {
  const still = useReducedMotion()
  const turned = useSharedValue(0)
  useEffect(() => {
    if (still) return
    turned.value = withRepeat(withTiming(FULL_TURN, { duration: TURN_MS, easing: Easing.linear }), -1)
    return () => cancelAnimation(turned)
  }, [still, turned])
  const turning = useAnimatedStyle(() => ({ transform: [{ rotate: `${turned.value}deg` }] }))
  return <Animated.View testID="spinning" style={turning}>{children}</Animated.View>
}
