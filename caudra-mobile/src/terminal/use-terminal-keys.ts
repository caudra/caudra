import { useEffect, useRef, type RefObject } from "react"
import { BackHandler } from "react-native"

import type { TerminalHandle } from "~/dom/terminal"
import { useTerminalPreference } from "~/terminal/preferences"
import { terminalKeys, type VolumeKey } from "../../modules/terminal-keys"

export const ESCAPE = "\x1b"
const VOLUME_LATCHES = { down: "Control", up: "Fn" } as const satisfies Record<VolumeKey, string>

/** While `ready` and the device chose so, volume down holds Ctrl and volume up Fn on `screen` for the next key, and
 * the volume stays as it was. */
export function useVolumeLatches(ready: boolean, screen: RefObject<TerminalHandle | null>) {
  const chosen = useTerminalPreference("volumeKeys")
  const taken = ready && chosen
  useEffect(() => {
    if (!taken || terminalKeys === null) return
    const keys = terminalKeys
    const subscription = keys.addListener("onVolumeKey", ({ key }) => screen.current?.latch(VOLUME_LATCHES[key]))
    keys.setVolumeKeys(true)
    return () => {
      keys.setVolumeKeys(false)
      subscription.remove()
    }
  }, [taken, screen])
}

/** While `shown` and the device chose so, Back hands `send` an Escape, unless `send` answers that nothing took it, and
 * then Back leaves. Answers whether Back sends Escape, so a full screen leaves Back alone. */
export function useBackSendsEscape(shown: boolean, send: (data: string) => boolean): boolean {
  const chosen = useTerminalPreference("backSendsEscape")
  const latestSend = useRef(send)
  latestSend.current = send
  useEffect(() => {
    if (!shown || !chosen) return
    const subscription = BackHandler.addEventListener("hardwareBackPress", () => latestSend.current(ESCAPE))
    return () => subscription.remove()
  }, [shown, chosen])
  return chosen
}

/** A haptic tap, if the device chose them for terminals. */
export function useKeyTap(): () => void {
  const chosen = useTerminalPreference("haptics")
  return () => {
    if (chosen) terminalKeys?.tap().catch((error: unknown) => console.debug("Caudra could not tap", error))
  }
}
