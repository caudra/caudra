import type { MouseEvent, PointerEvent } from "react"

const BAR_CLASS = "pointer-events-auto absolute left-1/2 flex -translate-x-1/2 overflow-hidden rounded-md border bg-popover text-popover-foreground shadow-md"
const ACTION_CLASS = "flex min-h-11 items-center px-3 text-sm whitespace-nowrap active:bg-accent"
const LIFTED = "pointerup"
const ENDS = [LIFTED, "pointercancel"] as const

export interface SelectionAction {
  label: string
  /** Acts on `selected`, the text that was selected as the button was pressed. */
  act: (selected: string) => void
}

/** A screen reader's activation clicks with no pointer. A finger's click follows its gesture. */
export function pointerless(event: MouseEvent): boolean {
  return !(event.nativeEvent as { pointerType?: string }).pointerType
}

/**
 * The selection's actions, above or below it. A button acts as the finger that pressed it lifts, on the text selected
 * as it went down, even when the selection or the bar went away in between, and it keeps its touch from the screen.
 */
export function SelectionBar({ top, actions, selected, onAct }: { top: number; actions: SelectionAction[]; selected: () => string; onAct: () => void }) {
  const press = (event: PointerEvent, act: SelectionAction["act"]) => {
    event.preventDefault()
    event.stopPropagation()
    const text = selected()
    const pointer = event.pointerId
    // On the window, which still hears the finger once the bar is gone.
    const ended = (end: globalThis.PointerEvent) => {
      if (end.pointerId !== pointer) return
      for (const type of ENDS) window.removeEventListener(type, ended, true)
      if (end.type !== LIFTED) return
      onAct()
      act(text)
    }
    for (const type of ENDS) window.addEventListener(type, ended, true)
  }
  return (
    <div className={BAR_CLASS} style={{ top }} onTouchStart={(event) => event.stopPropagation()}>
      {actions.map(({ label, act }) => (
        <button
          key={label}
          type="button"
          className={ACTION_CLASS}
          onPointerDown={(event) => press(event, act)}
          onClick={(event) => {
            if (!pointerless(event)) return
            onAct()
            act(selected())
          }}
        >
          {label}
        </button>
      ))}
    </div>
  )
}
