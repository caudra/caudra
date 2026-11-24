/** How long a key is held before it repeats or locks, as Android's long press. */
export const LONG_PRESS_MS = 400
export const REPEAT_MS = 50
/** How far above where it went down a finger must rise to pick the key's swipe-up alternative. */
export const SWIPE_UP_PX = 24

/** What holding a key does: nothing more, send it again and again, or lock it, for Ctrl, Alt and Fn. */
export type KeyHold = "none" | "repeat" | "lock"

export interface KeyGestureHost {
  press: () => void
  pressPopup: () => void
  lock: () => void
  showPopup: (shown: boolean) => void
}

/** Starts `fire` after `ms` and answers what stops it. */
export type Schedule = (ms: number, fire: () => void) => () => void

export interface KeyGesture {
  /** The finger is `rise` pixels above where it went down. */
  move: (rise: number) => void
  release: () => void
  cancel: () => void
}

/**
 * One finger on an extra key, after Termux's: a tap presses the key on release. Rising past `SWIPE_UP_PX` shows the
 * key's popup, which a release then presses instead, and coming back down shows the key again. Holding repeats the
 * key, or locks it, after `LONG_PRESS_MS`, and then the release presses nothing more. Showing the popup stops either.
 */
export function startKeyGesture(hold: KeyHold, hasPopup: boolean, host: KeyGestureHost, schedule: Schedule): KeyGesture {
  let held = false
  let popupShown = false
  let ended = false
  const repeat = () => {
    host.press()
    stop = schedule(REPEAT_MS, repeat)
  }
  const longPress = () => {
    held = true
    if (hold === "lock") host.lock()
    else repeat()
  }
  let stop = hold === "none" ? () => undefined : schedule(LONG_PRESS_MS, longPress)
  const finish = () => {
    ended = true
    stop()
    if (popupShown) host.showPopup(false)
  }
  return {
    move: (rise) => {
      const up = hasPopup && rise > SWIPE_UP_PX
      if (ended || up === popupShown) return
      if (up) stop()
      popupShown = up
      host.showPopup(up)
    },
    release: () => {
      if (ended) return
      const popup = popupShown
      finish()
      if (popup) host.pressPopup()
      else if (!held) host.press()
    },
    cancel: () => {
      if (!ended) finish()
    },
  }
}
