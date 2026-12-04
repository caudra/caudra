import { REDUCED_EFFECTS } from "#web/components/effects"
import type { Transition } from "@/drawing/slides"
import type { Position } from "./navigation"

/** How a move animates: a slide's transition, `slide` split by direction, or the crossfade of a step. */
export type Motion = "none" | "fade" | "slide-forward" | "slide-back" | "zoom" | "step"

const SLIDE_MS = 300
const STEP_MS = 150
const REDUCED_MOTION = "(prefers-reduced-motion: reduce)"

/** How the move from `from` to `to` animates. A move forward takes the transition of the slide it
 * reaches and one back the transition of the slide it leaves, so a slide comes and goes the same way;
 * a slide without one fades. Nothing animates while `reduced`. */
export function motionOf(from: Position, to: Position, transitionOf: (slide: number) => Transition | null, reduced: boolean): Motion {
  if (reduced || (from.slide === to.slide && from.step === to.step)) return "none"
  if (from.slide === to.slide) return "step"
  const forward = to.slide > from.slide
  const transition = transitionOf(forward ? to.slide : from.slide) ?? "fade"
  return transition === "slide" ? (forward ? "slide-forward" : "slide-back") : transition
}

export function motionMs(motion: Motion): number {
  return motion === "none" ? 0 : motion === "step" ? STEP_MS : SLIDE_MS
}

/** Whether the page asks for no animation: the Reduced effects setting, or the system's own. */
export function reducedMotion(): boolean {
  return document.documentElement.hasAttribute(REDUCED_EFFECTS) || matchMedia(REDUCED_MOTION).matches
}
