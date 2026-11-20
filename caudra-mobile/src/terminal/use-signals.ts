import { useEffect, useRef } from "react"
import { Alert } from "react-native"

import { useCurrentCheck } from "~/navigation/use-current-check"
import { nativeNotifier } from "~/servers/notifier"
import { copyText } from "~/ui/clipboard"

export const COPY_ASK = "Allow this terminal to copy to the clipboard?"
const COPY_ASK_BODY = "A program in it asked to copy text."
export const ALLOW_COPY = "Allow"
export const REFUSE_COPY = "Do not allow"
export const BELL_NOTICE = "The terminal rang the bell."
/** The fewest milliseconds between two notices of one terminal. */
export const NOTICE_INTERVAL_MS = 5000
/** How long a selection rests before it is copied, so a drag copies once. */
export const SELECTION_SETTLE_MS = 500

type CopyConsent = "asking" | "allowed" | "refused"

/** What the person answered each terminal, by the key its screen names it with, until the app quits. */
const consents = new Map<string, CopyConsent>()

/**
 * What a terminal screen says of its programs' notifications and clipboard writes, only while
 * `shown`. A notice shows at most once per interval. A program copies only once the person allowed
 * it, which the app asks once per `terminal` while it runs, and a selection copies once it rests.
 */
export function useTerminalSignals(shown: boolean, terminal: string) {
  const visible = useRef(shown)
  visible.current = shown
  const current = useCurrentCheck(shown, terminal)
  const lastNotice = useRef(-Infinity)
  const selection = useRef<ReturnType<typeof setTimeout>>(undefined)

  useEffect(() => () => clearTimeout(selection.current), [shown, terminal])

  const notice = (text: string) => {
    const now = Date.now()
    if (!visible.current || now - lastNotice.current < NOTICE_INTERVAL_MS) return
    lastNotice.current = now
    nativeNotifier.message(text)
  }

  const copyForProgram = (text: string) => {
    const consent = consents.get(terminal)
    if (consent === "allowed") {
      void copyText(text)
      return
    }
    if (consent !== undefined) return
    consents.set(terminal, "asking")
    const still = current()
    Alert.alert(COPY_ASK, COPY_ASK_BODY, [
      { text: REFUSE_COPY, style: "cancel", onPress: () => void consents.set(terminal, "refused") },
      {
        text: ALLOW_COPY,
        onPress: () => {
          consents.set(terminal, "allowed")
          if (still()) void copyText(text)
        },
      },
    ])
  }

  const clipboard = (text: string, source: "osc" | "selection") => {
    if (!visible.current) return
    if (source === "osc") {
      copyForProgram(text)
      return
    }
    clearTimeout(selection.current)
    const still = current()
    selection.current = setTimeout(() => {
      if (still()) void copyText(text)
    }, SELECTION_SETTLE_MS)
  }

  return { notice, clipboard }
}
