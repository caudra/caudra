import { createContext, useEffect, useRef, useState, type PointerEvent } from "react"

export const HOVER_DELAY_MS = 500

export function foreground() {
  return document.hasFocus() && document.visibilityState === "visible"
}

function onHoverInterrupted(cancel: () => void) {
  const controller = new AbortController()
  const options = { signal: controller.signal, capture: true }
  window.addEventListener("blur", cancel, { signal: controller.signal })
  document.addEventListener("visibilitychange", cancel, options)
  document.addEventListener("dragstart", cancel, options)
  document.addEventListener("pointercancel", cancel, options)
  document.addEventListener("pointerleave", cancel, { signal: controller.signal })
  return () => controller.abort()
}

export const HoverIntent = createContext<((active: boolean) => void) | null>(null)

export function useHoverIntent({ open, defaultOpen, onOpenChange }: {
  open?: boolean; defaultOpen?: boolean; onOpenChange?: (open: boolean) => void
}) {
  const [own, setOwn] = useState(defaultOpen ?? false)
  const visible = open ?? own
  const stop = useRef<() => void>(undefined)
  const end = () => {
    stop.current?.()
    stop.current = undefined
  }
  useEffect(() => end, [])
  const intent = (active: boolean) => {
    if (!active) end()
    else if (!stop.current && foreground()) stop.current = onHoverInterrupted(end)
  }
  const change = (next: boolean) => {
    if (next && (!stop.current || !foreground())) return
    if (open === undefined) setOwn(next)
    onOpenChange?.(next)
  }
  useEffect(() => {
    if (visible) return onHoverInterrupted(() => change(false))
  }, [visible, onOpenChange])
  return { intent, root: { open: visible, onOpenChange: change } }
}

export function useHover(closeDelay = 0) {
  const [hovered, setHovered] = useState(false)
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const stop = useRef<() => void>(undefined)
  const clear = () => {
    clearTimeout(timer.current)
    stop.current?.()
    stop.current = undefined
  }
  useEffect(() => clear, [])
  const cancel = () => {
    clear()
    setHovered(false)
  }
  const enter = (event: PointerEvent) => {
    if (event.pointerType !== "mouse" || event.buttons || !foreground()) return
    clear()
    stop.current = onHoverInterrupted(cancel)
    if (!hovered) timer.current = setTimeout(() => setHovered(foreground()), HOVER_DELAY_MS)
  }
  const leave = () => {
    if (!hovered || !closeDelay) return cancel()
    clearTimeout(timer.current)
    timer.current = setTimeout(cancel, closeDelay)
  }
  return { hovered, cancel, events: { onPointerEnter: enter, onPointerLeave: leave } }
}
