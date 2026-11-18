import { useEffect, useLayoutEffect, useRef, useState, type PointerEvent as ReactPointerEvent, type RefObject } from "react"

import type { QueueLane } from "@/acp/controls"
import { isBarrier, SECTIONS, type DropTarget, type Section, type TrayItem } from "@/composer/lanes"
import { pointOf, useClickGuard } from "#web/lib/drag"
import type { Point } from "#web/lib/edge-swipe"
import { useLongPress } from "#web/lib/long-press"

export const ROW_ATTRIBUTE = "data-queue-row"
export const SECTION_ATTRIBUTE = "data-queue-section"
const DRAGGING_ATTRIBUTE = "data-dragging"
/** Set on the tray while a drop clears the slid rows, so they take their new places without sliding back first. */
const DROPPED_ATTRIBUTE = "data-dropped"
/** How far the section a lane change lands in grows to hold the drop slot. */
const GROW_PROPERTY = "--queue-drop-grow"
/** The dragged row's height when the drag began, which it keeps and an empty section's drop area takes. */
const DRAG_HEIGHT_PROPERTY = "--queue-drag-height"
export const AREA_ATTRIBUTE = "data-queue-drop-area"
/** Room the lifted row's ring and shadow take around it, as `.queue-row[data-dragging]` in composer.css draws them.
 * A section's padding holds as much, so a row lifted where it rests stays put. */
const LIFT_ROOM_PX = 4
/** How near the tray's edge a dragged row scrolls it, and how far each frame scrolls. */
const EDGE_PX = 32
const SCROLL_STEP_PX = 12
const PRIMARY_BUTTON = 0
const HEADING = -1
const FREE: Travel = { highest: -Infinity, lowest: Infinity }

/** A row or section's span down the tray's scrolled content. */
export interface Span {
  top: number
  bottom: number
}

export interface RowLayout extends Span {
  id: number
}

export interface SectionLayout extends Span {
  section: Section
  rows: RowLayout[]
  /** The room an empty section drawn as a drop target holds for the row. */
  area?: Span
}

/** Where a drop at `y` lands: the section under it, or the nearest, and how many of its rows sit above. */
export function slotAt(layout: readonly SectionLayout[], y: number): { section: Section; slot: number } | null {
  const under = layout.find((section) => y < section.bottom) ?? layout.at(-1)
  if (!under) return null
  return { section: under.section, slot: under.rows.filter((row) => (row.top + row.bottom) / 2 < y).length }
}

/** How the tray makes room while row `id` is dragged toward `target`. */
export interface DragPlan {
  /** How far each section slides, in layout order. */
  sections: number[]
  /** How far each row slides within its section. */
  rows: number[][]
  /** How far the section a lane change lands in grows at its foot. */
  grow: number
  /** The gap the row lands in, or null where a drop does nothing. */
  slot: Span | null
}

/** The rows and headings between `id`'s place and `target`'s slot slide by the
 * row's height and `gap`, opening one gap where it lands and closing the one
 * it left, as a native sortable list does. An empty section already holds the
 * room, so nothing slides for it. Without a target nothing moves and the hole
 * the row left stays. */
export function dragPlan(layout: readonly SectionLayout[], id: number, target: DropTarget | null, gap: number): DragPlan {
  const blocks = layout.flatMap((section, at) => [{ at, row: HEADING }, ...section.rows.map((_, row) => ({ at, row }))])
  const spanOf = ({ at, row }: { at: number; row: number }) => layout[at].rows[row]
  const origin = blocks.findIndex((block) => block.row !== HEADING && spanOf(block).id === id)
  const landing = target ? layout.findIndex((section) => section.section === target.section) : -1
  const still: DragPlan = { sections: layout.map(() => 0), rows: layout.map((section) => section.rows.map(() => 0)), grow: 0, slot: null }
  if (!target || origin < 0 || landing < 0) return still
  if (layout[landing].rows.length === 0) return { ...still, slot: layout[landing].area ?? null }
  const dragged = spanOf(blocks[origin])
  const height = dragged.bottom - dragged.top
  const pitch = height + gap
  const before = blocks.findIndex((block) => block.at > landing || (block.at === landing && block.row >= target.slot))
  const into = before < 0 ? blocks.length : before
  const offsets = blocks.map((_, index) => (into <= index && index < origin ? pitch : origin < index && index < into ? -pitch : 0))
  const sections = layout.map((_, at) => offsets[blocks.findIndex((block) => block.at === at)])
  const rows = layout.map((section, at) =>
    section.rows.map((_, row) => {
      const index = blocks.findIndex((block) => block.at === at && block.row === row)
      return index === origin ? 0 : offsets[index] - sections[at]
    })
  )
  const grow = blocks[origin].at === landing ? 0 : pitch
  if (into === origin || into === origin + 1) return { sections, rows, grow, slot: { top: dragged.top, bottom: dragged.bottom } }
  const top =
    into < origin
      ? blocks[into].row === HEADING
        ? spanOf(blocks[into - 1]).bottom + gap
        : spanOf(blocks[into]).top
      : blocks[into - 1].row === HEADING
        ? spanOf(blocks[into]).top - pitch
        : spanOf(blocks[into - 1]).bottom - height
  return { sections, rows, grow, slot: { top, bottom: top + height } }
}

/** The range the top of a dragged row may take down the tray's content. */
export interface Travel {
  highest: number
  lowest: number
}

/** Where the top of dragged row `id` may go: anywhere but over a `barriers`
 * row of its own section, which it stops flush against on either side. */
export function travel(layout: readonly SectionLayout[], id: number, barriers: ReadonlySet<number>): Travel {
  const rows = layout.find((section) => section.rows.some((row) => row.id === id))?.rows ?? []
  const at = rows.findIndex((row) => row.id === id)
  if (at < 0) return FREE
  const above = rows.slice(0, at).findLast((row) => barriers.has(row.id))
  const below = rows.slice(at + 1).find((row) => barriers.has(row.id))
  return {
    highest: above?.bottom ?? -Infinity,
    lowest: below ? below.top - (rows[at].bottom - rows[at].top) : Infinity,
  }
}

/** The waiting `/compact` entries and the agent's guidance, which no drag moves a row past. */
function barriers(items: readonly TrayItem[]): Set<number> {
  return new Set(items.flatMap((item) => (isBarrier(item) ? [item.id] : [])))
}

function isSection(value: string | null): value is Section {
  return (SECTIONS as readonly string[]).includes(value ?? "")
}

/** Where `element` lies down `list`'s scrolled content, from layout offsets,
 * which no transform moves. */
function spanIn(element: HTMLElement, list: HTMLElement): Span {
  let top = 0
  for (let at: HTMLElement | null = element; at && at !== list; at = at.offsetParent as HTMLElement | null) top += at.offsetTop
  return { top, bottom: top + element.offsetHeight }
}

interface Measured {
  layout: SectionLayout[]
  /** Each section's element and its rows', in layout order. */
  elements: { section: HTMLElement; rows: HTMLElement[] }[]
}

/** The tray's sections and rows as they lie now. */
function measure(list: HTMLElement): Measured {
  const measured: Measured = { layout: [], elements: [] }
  for (const element of list.querySelectorAll<HTMLElement>(`[${SECTION_ATTRIBUTE}]`)) {
    const section = element.getAttribute(SECTION_ATTRIBUTE)
    if (!isSection(section)) continue
    const rows = [...element.querySelectorAll<HTMLElement>(`[${ROW_ATTRIBUTE}]`)]
    const spans = rows.map((row) => ({ id: Number(row.getAttribute(ROW_ATTRIBUTE)), ...spanIn(row, list) }))
    const area = element.querySelector<HTMLElement>(`[${AREA_ATTRIBUTE}]`)
    measured.layout.push({ section, ...spanIn(element, list), rows: spans, ...(area && { area: spanIn(area, list) }) })
    measured.elements.push({ section: element, rows })
  }
  return measured
}

function translate(offset: number): string {
  return offset === 0 ? "" : `translateY(${offset}px)`
}

/** Puts every section and row back where layout has it. */
function rest(list: HTMLElement) {
  for (const element of list.querySelectorAll<HTMLElement>(`[${SECTION_ATTRIBUTE}], [${ROW_ATTRIBUTE}]`)) {
    element.style.transform = ""
    element.style.removeProperty(GROW_PROPERTY)
  }
}

export interface Dragging {
  id: number
  /** The section and slot under the pointer, whether or not a drop there does anything. */
  hovered: { section: Section; slot: number } | null
  target: DropTarget | null
  /** The drop slot down the tray's content, or null where a drop does nothing. */
  slot: Span | null
}

/** A pointer that went down on a row's grip. */
interface Press {
  id: number
  pointer: number
  at: Point
  grip: HTMLElement
  /** How far below the top of the row as it shows the pointer took hold of
   * it: rows still sliding into place after a drop, or a sheet still sliding
   * open, carry the row away from its place, and the drag keeps it under the pointer. */
  grab: number
}

interface Gesture {
  id: number
  /** The lane the row waited in when the drag began; another lane ends the drag. */
  lane: QueueLane
  pointer: number
  grip: HTMLElement
  /** A finger, whose lift the long press already keeps from clicking. */
  touch: boolean
  /** How far below the row's top the pointer took hold of it. */
  grab: number
  /** The space between rows, which a slot opens with the row. */
  gap: number
  /** Where the row's own place sits on screen leaving the tray's scroll
   * aside; a section drawn above it moves that, and the tray scrolls it back. */
  anchor: number
  clientY: number
  frame: number | null
  listeners: AbortController
}

/** Lets a pointer on a row's grip drag it through the tray `list`: a mouse at
 * once, a finger after a long press. The window hears the gesture, so it ends
 * even when its row goes away. Each frame measures the tray afresh and slides
 * the rows aside as `dragPlan` says, so a listing that changes mid-drag moves
 * the drop with it, and one that takes the row away or moves it to another
 * lane ends the drag. `resolve` says what a drop at a slot does; Escape or a
 * cancelled pointer slide every row back. */
export function useQueueDrag({
  list,
  items,
  resolve,
  drop,
}: {
  list: RefObject<HTMLElement | null>
  items: readonly TrayItem[]
  resolve: (id: number, section: Section, slot: number) => DropTarget | null
  drop: (id: number, target: DropTarget) => void
}) {
  const [dragging, setDragging] = useState<Dragging | null>(null)
  const gesture = useRef<Gesture | null>(null)
  const pressed = useRef<Press | null>(null)
  const latest = useRef({ items, resolve, drop })
  latest.current = { items, resolve, drop }
  const click = useClickGuard()

  /** The slot at `y` down the tray's content, and what a drop there does. */
  const aim = (layout: readonly SectionLayout[], id: number, y: number) => {
    const hovered = slotAt(layout, y)
    return { hovered, target: hovered && latest.current.resolve(id, hovered.section, hovered.slot) }
  }

  const settle = (dropped: boolean) => {
    const current = gesture.current
    if (!current) return
    gesture.current = null
    current.listeners.abort()
    if (current.frame !== null) cancelAnimationFrame(current.frame)
    if (current.grip.hasPointerCapture(current.pointer)) current.grip.releasePointerCapture(current.pointer)
    const element = list.current
    const target =
      dropped && element
        ? aim(measure(element).layout, current.id, current.clientY - element.getBoundingClientRect().top + element.scrollTop).target
        : null
    const moves = target !== null && !(target.kind === "place" && target.unchanged)
    if (element) {
      if (moves) element.setAttribute(DROPPED_ATTRIBUTE, "")
      rest(element)
      element.style.removeProperty(DRAG_HEIGHT_PROPERTY)
      element.querySelector(`[${DRAGGING_ATTRIBUTE}]`)?.removeAttribute(DRAGGING_ATTRIBUTE)
      // Styles the cleared transforms with no transition, so the rows the drop reorders stay where they show.
      element.getBoundingClientRect()
      element.removeAttribute(DROPPED_ATTRIBUTE)
    }
    setDragging(null)
    if (dropped && !current.touch) click.arm()
    if (target && moves) latest.current.drop(current.id, target)
  }

  const frame = () => {
    const current = gesture.current
    const element = list.current
    if (!current || !element) return
    if (current.frame !== null) cancelAnimationFrame(current.frame)
    current.frame = null
    const { layout, elements } = measure(element)
    const origin = layout.findIndex((section) => section.rows.some((row) => row.id === current.id))
    const place = layout[origin]?.rows.findIndex((row) => row.id === current.id) ?? -1
    if (place < 0) return settle(false)
    const dragged = layout[origin].rows[place]
    const bounds = element.getBoundingClientRect()
    const scrolled = element.scrollTop
    const drift = bounds.top + dragged.top - current.anchor
    current.anchor = bounds.top + dragged.top
    const edge = current.clientY < bounds.top + EDGE_PX ? -1 : current.clientY > bounds.bottom - EDGE_PX ? 1 : 0
    // The dragged row's transform stretches scrollHeight, so the rows' own extent bounds the scroll.
    const end = layout[layout.length - 1].bottom
    const most = Math.max(end - element.clientHeight, scrolled)
    const scrollTo = Math.min(Math.max(scrolled + drift + edge * SCROLL_STEP_PX, 0), most)
    const y = current.clientY - bounds.top + scrollTo
    const { hovered, target } = aim(layout, current.id, y)
    const plan = dragPlan(layout, current.id, target, current.gap)
    // A lane change keeps the entry's place in the queue, so no `/compact` bars the row's way to the other lane.
    const barred = target?.kind === "lane" ? FREE : travel(layout, current.id, barriers(latest.current.items))
    const highest = Math.max(scrollTo + LIFT_ROOM_PX, barred.highest)
    const lowest = Math.min(Math.min(scrollTo + element.clientHeight, end) - LIFT_ROOM_PX - (dragged.bottom - dragged.top), barred.lowest)
    const lifted = Math.min(Math.max(y - current.grab, highest), Math.max(lowest, highest))
    elements.forEach(({ section, rows }, at) => {
      section.style.transform = translate(plan.sections[at])
      if (plan.grow > 0 && layout[at].section === target?.section) section.style.setProperty(GROW_PROPERTY, `${plan.grow}px`)
      else section.style.removeProperty(GROW_PROPERTY)
      rows.forEach((row, index) => {
        if (at !== origin || index !== place) row.style.transform = translate(plan.rows[at][index])
      })
    })
    elements[origin].rows[place].style.transform = `translateY(${lifted - dragged.top - plan.sections[origin]}px)`
    if (scrollTo !== scrolled) {
      element.scrollTop = scrollTo
      schedule()
    }
    const next: Dragging = { id: current.id, hovered, target, slot: plan.slot }
    setDragging((shown) => (shown && JSON.stringify(shown) === JSON.stringify(next) ? shown : next))
  }

  function schedule() {
    const current = gesture.current
    if (current && current.frame === null) current.frame = requestAnimationFrame(frame)
  }

  const begin = ({ id, pointer, at, grip, grab }: Press, touch: boolean) => {
    const element = list.current
    const row = grip.closest<HTMLElement>(`[${ROW_ATTRIBUTE}]`)
    const lane = latest.current.items.find((item) => item.id === id)?.lane
    if (!element || !row || !lane) return
    grip.setPointerCapture(pointer)
    row.setAttribute(DRAGGING_ATTRIBUTE, "")
    element.style.setProperty(DRAG_HEIGHT_PROPERTY, `${row.offsetHeight}px`)
    const listeners = new AbortController()
    const options = { capture: true, signal: listeners.signal }
    const top = element.getBoundingClientRect().top
    const place = spanIn(row, element).top
    const current: Gesture = {
      id,
      lane,
      pointer,
      grip,
      touch,
      grab,
      gap: row.parentElement ? parseFloat(getComputedStyle(row.parentElement).rowGap) || 0 : 0,
      anchor: top + place,
      clientY: at.y,
      frame: null,
      listeners,
    }
    gesture.current = current
    window.addEventListener("pointermove", (event) => {
      if (event.pointerId !== pointer) return
      current.clientY = event.clientY
      schedule()
    }, options)
    window.addEventListener("pointerup", (event) => event.pointerId === pointer && settle(true), options)
    window.addEventListener("pointercancel", (event) => event.pointerId === pointer && settle(false), options)
    window.addEventListener("blur", () => settle(false), options)
    window.addEventListener("keydown", (event) => {
      if (event.key !== "Escape") return
      event.preventDefault()
      event.stopPropagation()
      settle(false)
    }, options)
    schedule()
  }

  const longPress = useLongPress(() => {
    const held = pressed.current
    if (held) begin(held, true)
  })

  // Each render may draw or drop rows and sections, so the tray settles them before it paints.
  useLayoutEffect(() => {
    const current = gesture.current
    if (!current) return
    const entry = items.find((item) => item.id === current.id)
    if (entry?.lane === current.lane) frame()
    else settle(false)
  })

  useEffect(() => {
    const element = list.current
    if (!element) return
    const holdStill = (event: TouchEvent) => {
      if (gesture.current) event.preventDefault()
    }
    element.addEventListener("touchmove", holdStill, { passive: false })
    return () => element.removeEventListener("touchmove", holdStill)
  }, [list])

  useEffect(() => () => settle(false), [])

  const grip = (id: number) => ({
    onPointerDown(event: ReactPointerEvent<HTMLElement>) {
      longPress.onPointerDown(event)
      if (!event.isPrimary || gesture.current) return
      const row = event.currentTarget.closest<HTMLElement>(`[${ROW_ATTRIBUTE}]`)
      if (!row) return
      const at = pointOf(event)
      pressed.current = { id, pointer: event.pointerId, at, grip: event.currentTarget, grab: at.y - row.getBoundingClientRect().top }
      if (event.pointerType === "touch" || event.button !== PRIMARY_BUTTON) return
      event.preventDefault()
      begin(pressed.current, false)
    },
    onPointerMove: longPress.onPointerMove,
    onPointerUp() {
      longPress.onPointerUp()
      pressed.current = null
    },
    onPointerCancel() {
      longPress.onPointerCancel()
      pressed.current = null
    },
  })

  return { dragging, grip, onClickCapture: click.onClickCapture, onPointerDownCapture: click.disarm }
}
