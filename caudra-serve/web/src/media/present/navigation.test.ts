import { expect, test } from "bun:test"

import type { Slide } from "@/drawing/slides"
import { jumpTo, locate, nextStep, placed, previousStep, slideAway, type Place, type Position } from "./navigation"

/** Steps of each slide of a deck of three: the first has none, the second two, the last one. */
const STEPS = [0, 2, 1]
const COUNT = STEPS.length
const stepsAt = (slide: number) => STEPS[slide] ?? 0
const slide = (id: string): Slide => ({ id, name: null, box: { left: 0, top: 0, width: 1, height: 1, points: [] }, notes: null, hidden: false, transition: null })
const DECK = ["a", "b", "c"].map(slide)
const at = (slide: number, step: number): Position => ({ slide, step })

test.each([
  [at(0, 0), at(1, 0)],
  [at(1, 0), at(1, 1)],
  [at(1, 2), at(2, 0)],
  [at(2, 1), at(2, 1)],
])("the next step from %o is %o", (from, to) => {
  expect(nextStep(from, COUNT, stepsAt)).toEqual(to)
})

test.each([
  [at(0, 0), at(0, 0)],
  [at(1, 1), at(1, 0)],
  [at(1, 0), at(0, 0)],
  [at(2, 0), at(1, 2)],
])("the previous step from %o is %o, the previous slide showing every step", (from, to) => {
  expect(previousStep(from, stepsAt)).toEqual(to)
})

test.each([
  [at(1, 2), 1, at(2, 0)],
  [at(1, 2), -1, at(0, 0)],
  [at(2, 1), 1, at(2, 0)],
  [at(0, 0), -1, at(0, 0)],
])("a slide away from %o by %d lands on %o, at its start", (from, by, to) => {
  expect(slideAway(from, by, COUNT)).toEqual(to)
})

test.each([
  [-4, at(0, 0)],
  [1, at(1, 0)],
  [9, at(2, 0)],
])("jumping to slide index %d lands on %o", (index, to) => {
  expect(jumpTo(index, COUNT)).toEqual(to)
})

test.each<[string, readonly Slide[], Place, Position]>([
  ["a moved frame keeps its slide and step", [DECK[1]!, DECK[0]!, DECK[2]!], { id: "b", slide: 1, step: 2 }, at(0, 2)],
  ["a step past the slide's steps keeps to its last", DECK, { id: "c", slide: 2, step: 5 }, at(2, 1)],
  ["a deleted frame lands on the start of the slide now at its index", [DECK[0]!, DECK[2]!], { id: "b", slide: 1, step: 1 }, at(1, 0)],
  ["a deleted last frame lands on the new last slide", [DECK[0]!, DECK[1]!], { id: "c", slide: 2, step: 1 }, at(1, 0)],
  ["a place without a frame keeps its index and step", DECK, { id: null, slide: 1, step: 2 }, at(1, 2)],
  ["a place without a frame past the end lands on the last slide", DECK, { id: null, slide: 7, step: 2 }, at(2, 0)],
])("%s", (_, slides, place, expected) => {
  expect(locate(slides, place, (index) => stepsAt(DECK.indexOf(slides[index]!)))).toEqual(expected)
})

test("a placed position names its slide's frame", () => {
  expect(placed(DECK, at(2, 1))).toEqual({ id: "c", slide: 2, step: 1 })
})
