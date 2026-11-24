import { requireOptionalNativeModule, type EventSubscription } from "expo-modules-core"

/** Volume down holds Ctrl for the next key, volume up Fn. */
export type VolumeKey = "down" | "up"

interface TerminalKeysModule {
  /** The system's key click, as the touch feedback setting allows. */
  tap(): Promise<void>
  /** Takes the volume keys from the system while `enabled`, except a full hardware keyboard's. */
  setVolumeKeys(enabled: boolean): void
  addListener(event: "onVolumeKey", listener: (event: { key: VolumeKey }) => void): EventSubscription
}

/** Android's terminal key module; null elsewhere. */
export const terminalKeys = requireOptionalNativeModule<TerminalKeysModule>("CaudraTerminalKeys")
