import { useCallback, useLayoutEffect, useSyncExternalStore } from "react"

interface Pin {
  /** What the reader chose, which wins over anything the page decides. */
  chosen?: boolean
  /** Whether the row's condition has held at some committed draw, which it never takes back. */
  ever: boolean
}

/** More rows than a long session draws, so a row scrolled away and back finds its pin. */
const MAX_PINS = 4096
const UNPINNED: Pin = { ever: false }
const pins = new Map<string, Pin>()
const listeners = new Map<string, Set<() => void>>()

function update(key: string, change: (pin: Pin) => Pin) {
  const previous = pins.get(key) ?? UNPINNED
  const pin = change(previous)
  if (pin === previous) return
  pins.delete(key)
  pins.set(key, pin)
  if (pins.size > MAX_PINS) pins.delete(pins.keys().next().value!)
  listeners.get(key)?.forEach((listener) => listener())
}

function listen(key: string, listener: () => void): () => void {
  const keyed = listeners.get(key) ?? new Set()
  keyed.add(listener)
  listeners.set(key, keyed)
  return () => {
    keyed.delete(listener)
    if (keyed.size === 0) listeners.delete(key)
  }
}

function choose(key: string, open: boolean) {
  update(key, (pin) => ({ ...pin, chosen: open }))
}

/** Opens the row `key` as though the reader had, drawn or not. */
export function openRow(key: string) {
  choose(key, true)
}

/** The pin of the row `key`, which records once a draw with `now` true commits. */
function usePin(key: string, now: boolean): Pin {
  const snapshot = () => pins.get(key) ?? UNPINNED
  const pin = useSyncExternalStore(
    useCallback((listener: () => void) => listen(key, listener), [key]),
    snapshot,
    snapshot
  )
  useLayoutEffect(() => {
    if (now) update(key, (pin) => (pin.ever ? pin : { ...pin, ever: true }))
  }, [key, now])
  return pin
}

/** Whether `now` has held for the row `key` at some draw, remembered past the
 * row as its pin is, so a row that showed a frame keeps it once it settles. */
export function useEver(key: string, now: boolean): boolean {
  const pin = usePin(key, now)
  return now || pin.ever
}

/** Whether the row `key` shows its body: as the reader last chose, else
 * open once `auto` has been true while it was drawn, until `folded` says the
 * work that opened it is behind the reader. The pin outlives the row, which
 * the list draws again when it scrolls back, so a row the reader opened or
 * closed by hand stays so. While `lasting` is false, `auto` opens the row
 * only for as long as it holds. */
export function useOpen(key: string, auto: boolean, folded = false, lasting = true): [boolean, (open: boolean) => void] {
  const pin = usePin(key, auto && lasting)
  const chooseOpen = useCallback((open: boolean) => choose(key, open), [key])
  return [pin.chosen ?? ((auto || pin.ever) && !folded), chooseOpen]
}
