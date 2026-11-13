import { useCallback, useState } from "react"

interface Pin {
  /** What the reader chose, which wins over anything the page decides. */
  chosen?: boolean
  /** Whether the page has opened it on its own, which it never takes back. */
  opened: boolean
}

/** More rows than a long session draws, so a row scrolled away and back finds its pin. */
const MAX_PINS = 4096
const pins = new Map<string, Pin>()

function remember(key: string, pin: Pin) {
  pins.delete(key)
  pins.set(key, pin)
  if (pins.size > MAX_PINS) pins.delete(pins.keys().next().value!)
}

const seen = new Set<string>()

/** Whether `now` has held for the row `key` at some draw, remembered past the
 * row as its pin is, so a row that showed a frame keeps it once it settles. */
export function useEver(key: string, now: boolean): boolean {
  if (now && !seen.has(key)) {
    seen.add(key)
    if (seen.size > MAX_PINS) seen.delete(seen.values().next().value!)
  }
  return now || seen.has(key)
}

/** Whether the row `key` shows its body: as the reader last chose, else
 * open once `auto` has been true while it was drawn, until `folded` says the
 * work that opened it is behind the reader. The pin outlives the row, which
 * the list draws again when it scrolls back, so a row the reader opened or
 * closed by hand stays so. */
export function useOpen(key: string, auto: boolean, folded = false): [boolean, (open: boolean) => void] {
  const [, redraw] = useState(0)
  let pin = pins.get(key)
  if (pin === undefined || (auto && !pin.opened)) {
    pin = { ...pin, opened: auto }
    remember(key, pin)
  }
  const choose = useCallback(
    (open: boolean) => {
      remember(key, { opened: pins.get(key)?.opened ?? false, chosen: open })
      redraw((count) => count + 1)
    },
    [key]
  )
  return [pin.chosen ?? (pin.opened && !folded), choose]
}
