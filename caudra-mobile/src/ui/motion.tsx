import Animated, { FadeIn, FadeOut, LinearTransition, ReduceMotion } from "react-native-reanimated"
import { withUniwind } from "uniwind"

const FADE_MS = 150

/** A view that animates in, out and between layouts, still when the system asks for reduced motion. */
export const MotionView = withUniwind(Animated.View)

export const FADE = {
  entering: FadeIn.duration(FADE_MS).reduceMotion(ReduceMotion.System),
  exiting: FadeOut.duration(FADE_MS).reduceMotion(ReduceMotion.System),
}

/** For rows a list removes, so the rest close the gap. Rows mount as a list scrolls, so they do not fade in, and rows
 * that grow while they stream never get it. */
export const ROW_MOTION = { exiting: FADE.exiting, layout: LinearTransition.duration(FADE_MS).reduceMotion(ReduceMotion.System) }
