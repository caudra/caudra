import { afterEach, expect, test } from "bun:test"

import { REDUCED_EFFECTS } from "#web/components/effects"
import type { Transition } from "@/drawing/slides"
import { motionOf, reducedMotion, type Motion } from "./transition"

/** The transition each of three slides takes: the second none of its own, the third `slide`. */
const TRANSITIONS: (Transition | null)[] = ["zoom", null, "slide"]
const transitionOf = (slide: number) => TRANSITIONS[slide] ?? null

afterEach(() => document.documentElement.removeAttribute(REDUCED_EFFECTS))

test.each<[string, [number, number], [number, number], Motion]>([
  ["a step crossfades", [1, 0], [1, 1], "step"],
  ["a slide without a transition fades", [0, 0], [1, 0], "fade"],
  ["forward takes the transition of the slide reached", [1, 0], [2, 0], "slide-forward"],
  ["back takes the transition of the slide left", [2, 0], [1, 2], "slide-back"],
  ["back from a slide without a transition fades", [1, 0], [0, 0], "fade"],
  ["a jump takes the transition of the slide reached", [2, 0], [0, 0], "slide-back"],
  ["staying put moves nothing", [1, 1], [1, 1], "none"],
])("%s", (_, [fromSlide, fromStep], [toSlide, toStep], motion) => {
  expect(motionOf({ slide: fromSlide, step: fromStep }, { slide: toSlide, step: toStep }, transitionOf, false)).toBe(motion)
})

test("nothing animates while motion is reduced", () => {
  expect(motionOf({ slide: 0, step: 0 }, { slide: 2, step: 0 }, transitionOf, true)).toBe("none")
})

test("the Reduced effects setting reduces motion", () => {
  document.documentElement.setAttribute(REDUCED_EFFECTS, "")
  expect(reducedMotion()).toBe(true)
})
