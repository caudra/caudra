import type { Slide } from "@/drawing/slides"

/** Where Present stands: a slide's index among the slides it shows, and how many of the slide's
 * steps it has revealed, 0 for none. */
export interface Position {
  slide: number
  step: number
}

/** A position and the frame its slide shows, null when it is not known, so a changed deck keeps the
 * slide by its frame wherever the slide moved. */
export interface Place extends Position {
  id: string | null
}

/** How many steps the slide at an index reveals one by one. */
export type StepsAt = (slide: number) => number

export const FIRST: Position = { slide: 0, step: 0 }

/** The next step, or the next slide's start once the slide shows every step. */
export function nextStep(at: Position, count: number, stepsAt: StepsAt): Position {
  if (at.step < stepsAt(at.slide)) return { slide: at.slide, step: at.step + 1 }
  return at.slide < count - 1 ? { slide: at.slide + 1, step: 0 } : at
}

/** The next step or slide, or null at the end of the deck. */
export function following(at: Position, count: number, stepsAt: StepsAt): Position | null {
  const next = nextStep(at, count, stepsAt)
  return next === at ? null : next
}

/** The step a picture of `at` names, none when it shows every step, so the last step shares the
 * picture of the whole slide. */
export function pictureStep({ slide, step }: Position, stepsAt: StepsAt): number | undefined {
  return step < stepsAt(slide) ? step : undefined
}

/** The previous step, or the previous slide with every step shown once the slide shows none. */
export function previousStep(at: Position, stepsAt: StepsAt): Position {
  if (at.step > 0) return { slide: at.slide, step: at.step - 1 }
  return at.slide > 0 ? { slide: at.slide - 1, step: stepsAt(at.slide - 1) } : at
}

/** The start of the slide `by` slides away, kept within the `count` slides. */
export function slideAway(at: Position, by: number, count: number): Position {
  return jumpTo(at.slide + by, count)
}

/** The start of the slide at `slide`, kept within the `count` slides. */
export function jumpTo(slide: number, count: number): Position {
  return { slide: Math.max(0, Math.min(count - 1, slide)), step: 0 }
}

/** Where `place` stands among `slides`: at its frame wherever the frame now sits, or at its index
 * when it names no frame, its step kept to the steps the slide has; or, when the frame is gone or
 * the index past the end, at the start of the slide now at that index, or of the last. */
export function locate(slides: readonly Slide[], place: Place, stepsAt: StepsAt): Position {
  const found = place.id === null ? place.slide : slides.findIndex(({ id }) => id === place.id)
  if (found < 0 || found >= slides.length) return jumpTo(place.slide, slides.length)
  return { slide: found, step: Math.max(0, Math.min(stepsAt(found), place.step)) }
}

/** `at` with the frame its slide shows. */
export function placed(slides: readonly Slide[], at: Position): Place {
  return { ...at, id: slides[at.slide]?.id ?? null }
}
