import { useContext, useEffect, useState } from "react"

import { NearRoot } from "#web/chat/near"
import { scrollerOf } from "#web/lib/scroller"

/** Runs a callback on the next frame; the function it returns cancels it. */
export type FrameClock = (run: () => void) => () => void

type Waiter = { distance: () => number; grant: () => void; settled: (() => void) | null }

const animationFrame: FrameClock = run => {
  const frame = requestAnimationFrame(run)
  return () => cancelAnimationFrame(frame)
}

/** Lets one waiter mount at a time, the one nearest the view first, so
 * editors that come near the view together do not all build in one frame.
 * The next waits for a frame after the last granted one is withdrawn, which
 * its owner does once its mount committed, so React cannot fold several
 * mounts into one slow commit. */
export class MountQueue {
  private readonly waiting = new Set<Waiter>()
  private readonly nextFrame: FrameClock
  private cancelFrame: (() => void) | null = null
  private holds = 0

  constructor(nextFrame: FrameClock = animationFrame) {
    this.nextFrame = nextFrame
  }

  /** Calls `grant` on a coming frame, once no waiter is nearer the view by
   * `distance`, which each frame reads again. The returned function withdraws
   * it, or once granted, lets the next waiter go. */
  enqueue(distance: () => number, grant: () => void): () => void {
    const waiter: Waiter = { distance, grant, settled: null }
    this.waiting.add(waiter)
    this.cancelFrame ??= this.nextFrame(() => this.grantNearest())
    return () => {
      if (waiter.settled) { waiter.settled(); return }
      this.waiting.delete(waiter)
      if (this.waiting.size > 0) return
      this.cancelFrame?.()
      this.cancelFrame = null
    }
  }

  /** Grants nothing until the returned function runs, then goes on in the next frame. */
  hold(): () => void {
    this.holds++
    let held = true
    return () => {
      if (!held) return
      held = false
      if (--this.holds === 0 && this.waiting.size > 0) this.cancelFrame ??= this.nextFrame(() => this.grantNearest())
    }
  }

  private grantNearest() {
    this.cancelFrame = null
    if (this.holds > 0) return
    let nearest: { waiter: Waiter; distance: number } | null = null
    for (const waiter of this.waiting) {
      const distance = waiter.distance()
      if (nearest === null || distance < nearest.distance) nearest = { waiter, distance }
    }
    if (nearest === null) return
    this.waiting.delete(nearest.waiter)
    nearest.waiter.settled = this.hold()
    nearest.waiter.grant()
  }
}

const DIFF_MOUNTS = new MountQueue()

/** Keeps diffs from mounting until the returned function runs. */
export const holdDiffMounts = () => DIFF_MOUNTS.hold()

/** How far `element` lies outside the part of `scroller` in view, or of the
 * window when null; zero while any of it shows. */
export function distanceToView(element: Element, scroller: Element | null): number {
  const box = element.getBoundingClientRect()
  const view = scroller?.getBoundingClientRect() ?? { top: 0, bottom: window.innerHeight }
  return Math.max(0, view.top - box.bottom, box.top - view.bottom)
}

/** Whether what `element` holds may mount: false until it is `wanted` and
 * the queue gives it a frame, then true for good. The commit that mounts it
 * withdraws the turn, which lets the next one go. */
export function useMountTurn(element: Element | null, wanted: boolean, queue: MountQueue = DIFF_MOUNTS): boolean {
  const root = useContext(NearRoot)
  const [granted, setGranted] = useState(false)
  useEffect(() => {
    if (!wanted || granted || element === null) return
    const scroller = root ?? scrollerOf(element)
    return queue.enqueue(() => distanceToView(element, scroller), () => setGranted(true))
  }, [wanted, granted, element, root, queue])
  return granted
}
