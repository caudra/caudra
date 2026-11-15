import { useEffect, useRef, useState } from "react"

/** A polite live region's text and a way to set it. The text clears first,
 * so the same words said twice are read twice. */
export function useAnnouncer(): [string, (text: string) => void] {
  const [spoken, setSpoken] = useState("")
  const frame = useRef(0)
  useEffect(() => () => cancelAnimationFrame(frame.current), [])
  const announce = (text: string) => {
    setSpoken("")
    cancelAnimationFrame(frame.current)
    frame.current = requestAnimationFrame(() => setSpoken(text))
  }
  return [spoken, announce]
}

/** Whether focus fell back to the page, as it does when its element goes away. */
export function focusDropped(): boolean {
  return document.activeElement === null || document.activeElement === document.body
}
