import { useRef } from "react"
import { Alert } from "react-native"
import { getStringAsync } from "expo-clipboard"

import type { TokenStorage } from "@/store"
import { useCurrentCheck } from "~/navigation/use-current-check"
import { nativeNotifier } from "~/servers/notifier"
import { chooseClipboardAccess, clipboardAccess, type ClipboardUse } from "~/terminal/clipboard-access"
import { copyText } from "~/ui/clipboard"

export const COPY_ASK = "Allow this terminal to copy to the clipboard?"
export const READ_ASK = "Allow this terminal to read the clipboard?"
const ASKS: Record<ClipboardUse, { title: string; body: string }> = {
  write: { title: COPY_ASK, body: "A program in it asked to copy text." },
  read: { title: READ_ASK, body: "A program in it asked for the text on the clipboard, which may hold a password." },
}
export const ALLOW_ONCE = "Allow once"
export const ALWAYS_ALLOW = "Always allow"
export const REFUSE = "Do not allow"
export const BELL_NOTICE = "The terminal rang the bell."
/** The fewest milliseconds between two notices of one terminal. */
export const NOTICE_INTERVAL_MS = 5000

type Answer = "once" | "always" | "refused"

/** Each terminal's uses of the clipboard the person refused or is being asked about, until the app quits, so a
 * program that keeps asking cannot raise one alert after another. */
const held = new Map<string, "asking" | "refused">()

/**
 * What a terminal screen says of its programs' notifications and clipboard use, only while `shown`. A notice
 * shows at most once per interval. A program copies or reads the clipboard only as the server's choice in
 * `storage` says, asking the person where it says to. A selection copies as its Copy button asks.
 */
export function useTerminalSignals(shown: boolean, terminal: string, storage: TokenStorage) {
  const visible = useRef(shown)
  visible.current = shown
  const current = useCurrentCheck(shown, terminal)
  const lastNotice = useRef(-Infinity)

  const notice = (text: string) => {
    const now = Date.now()
    if (!visible.current || now - lastNotice.current < NOTICE_INTERVAL_MS) return
    lastNotice.current = now
    nativeNotifier.message(text)
  }

  const allowed = async (use: ClipboardUse): Promise<boolean> => {
    const choice = clipboardAccess(storage)[use]
    if (choice !== "ask") return choice === "always"
    const asked = `${use} ${terminal}`
    if (held.has(asked)) return false
    held.set(asked, "asking")
    const still = current()
    const answer = await new Promise<Answer>((resolve) =>
      Alert.alert(ASKS[use].title, ASKS[use].body, [
        { text: REFUSE, style: "cancel", onPress: () => resolve("refused") },
        { text: ALLOW_ONCE, onPress: () => resolve("once") },
        { text: ALWAYS_ALLOW, onPress: () => resolve("always") },
      ])
    )
    if (answer === "refused") held.set(asked, "refused")
    else held.delete(asked)
    if (answer === "always") chooseClipboardAccess(storage, use, "always")
    return answer !== "refused" && still()
  }

  const copyForProgram = async (text: string) => {
    if (await allowed("write")) await copyText(text)
  }

  const clipboard = (text: string, source: "osc" | "selection") => {
    if (!visible.current) return
    if (source === "osc") void copyForProgram(text)
    else void copyText(text)
  }

  /** The clipboard's text for a program that asked to read it, or `null` to refuse, which the terminal answers as empty. */
  const clipboardRead = async (): Promise<string | null> => {
    if (!visible.current || !(await allowed("read"))) return null
    return getStringAsync().catch(() => null)
  }

  return { notice, clipboard, clipboardRead }
}
