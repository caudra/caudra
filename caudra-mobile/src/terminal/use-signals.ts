import { useEffect, useRef } from "react"
import { Alert } from "react-native"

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

type CopyConsent = "ask" | "asking" | "allowed" | "refused"

/**
 * What a terminal screen says of its programs' notifications and clipboard writes. A notice shows
 * only while `shown`, at most one per interval. A program copies only once the person allowed it,
 * which the screen asks the first time, and a selection copies once it rests.
 */
export function useTerminalSignals(shown: boolean) {
  const visible = useRef(shown)
  visible.current = shown
  const lastNotice = useRef(-Infinity)
  const consent = useRef<CopyConsent>("ask")
  const selection = useRef<ReturnType<typeof setTimeout>>(undefined)

  useEffect(() => () => clearTimeout(selection.current), [])

  const notice = (text: string) => {
    const now = Date.now()
    if (!visible.current || now - lastNotice.current < NOTICE_INTERVAL_MS) return
    lastNotice.current = now
    nativeNotifier.message(text)
  }

  const copyForProgram = (text: string) => {
    if (consent.current === "allowed") {
      void copyText(text)
      return
    }
    if (consent.current !== "ask") return
    consent.current = "asking"
    Alert.alert(COPY_ASK, COPY_ASK_BODY, [
      { text: REFUSE_COPY, style: "cancel", onPress: () => void (consent.current = "refused") },
      {
        text: ALLOW_COPY,
        onPress: () => {
          consent.current = "allowed"
          void copyText(text)
        },
      },
    ])
  }

  const clipboard = (text: string, source: "osc" | "selection") => {
    if (source === "osc") {
      copyForProgram(text)
      return
    }
    clearTimeout(selection.current)
    selection.current = setTimeout(() => void copyText(text), SELECTION_SETTLE_MS)
  }

  return { notice, clipboard }
}
