import { useEffect, useRef, useState } from "react"

export const CONFIRM_MS = 3000

export function useInlineConfirm(action: () => void) {
  const [armed, setArmed] = useState(false)
  const ref = useRef<HTMLButtonElement>(null)
  useEffect(() => {
    if (!armed) return
    const disarm = () => setArmed(false)
    const key = (event: KeyboardEvent) => { if (event.key === "Escape") disarm() }
    const outside = (event: PointerEvent) => { if (!(event.target instanceof Node) || !ref.current?.contains(event.target)) disarm() }
    const timer = setTimeout(disarm, CONFIRM_MS)
    document.addEventListener("keydown", key)
    document.addEventListener("pointerdown", outside)
    return () => { clearTimeout(timer); document.removeEventListener("keydown", key); document.removeEventListener("pointerdown", outside) }
  }, [armed])
  return { armed, ref, onBlur: () => setArmed(false), onClick: () => { if (armed) { setArmed(false); action() } else setArmed(true) } }
}
