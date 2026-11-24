import { useEffect, useId } from "react"
import { activateKeepAwakeAsync, deactivateKeepAwake } from "expo-keep-awake"
import { useIsFocused } from "expo-router"
import type { LucideIcon } from "lucide-react-native"

import { useForeground } from "~/terminal/use-foreground"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { screenChoices, useScreenChoice, type ScreenKind } from "~/ui/screen-choices"

export const KEEP_AWAKE_KEY = "caudra.keep-awake"
export const KEEP_SCREEN_ON = "Keep screen on"
export const LET_SCREEN_TURN_OFF = "Let screen turn off"

const choices = screenChoices(KEEP_AWAKE_KEY, "keep screen on")
/** Whether each kind of screen keeps the display on while it shows, on this device. */
export const keepAwakeChoices = choices.store
export const chooseKeepAwake = choices.choose

/** The button that changes the device's choice for a kind, named for what a press does. */
export type KeepAwakeAction = { kept: boolean; label: string; icon: LucideIcon; toggle: () => void }

export function useKeepAwakeChoice(kind: ScreenKind): boolean {
  return useScreenChoice(keepAwakeChoices(), kind)
}

export function useKeepAwakeAction(kind: ScreenKind): KeepAwakeAction {
  const kept = useKeepAwakeChoice(kind)
  return {
    kept,
    label: kept ? LET_SCREEN_TURN_OFF : KEEP_SCREEN_ON,
    icon: kept ? icons.letScreenTurnOff : icons.keepScreenOn,
    toggle: () => chooseKeepAwake(kind, !kept),
  }
}

/**
 * Keeps the display on while a screen of `kind` has focus with the app in the foreground, if the device chose so
 * for the kind. It only flags the window, and holds no CPU wake lock.
 */
export function useKeepScreenOn(kind: ScreenKind): KeepAwakeAction {
  const action = useKeepAwakeAction(kind)
  const focused = useIsFocused()
  const foreground = useForeground()
  const tag = useId()
  const awake = action.kept && focused && foreground

  useEffect(() => {
    if (!awake) return
    activateKeepAwakeAsync(tag).catch((error: unknown) => console.warn("Caudra could not keep the screen on", error))
    return () => {
      deactivateKeepAwake(tag).catch((error: unknown) => console.warn("Caudra could not let the screen turn off", error))
    }
  }, [awake, tag])

  return action
}

/** The keep screen on button a full screen shows in place of its hidden header's. */
export function KeepAwakeButton({ action }: { action: KeepAwakeAction }) {
  return <IconButton testID="full-screen-keep-awake" icon={action.icon} label={action.label} selected={action.kept} onPress={action.toggle} />
}
