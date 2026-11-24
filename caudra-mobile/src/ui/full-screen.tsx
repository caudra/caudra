import { useCallback, useEffect, useState, type ReactNode } from "react"
import { BackHandler, Platform, View, type ViewStyle } from "react-native"
import { NavigationBar } from "expo-navigation-bar"
import { useIsFocused } from "expo-router"
import { StatusBar } from "expo-status-bar"
import { useSafeAreaInsets, type EdgeInsets } from "react-native-safe-area-context"

import { EXIT_FULL_SCREEN } from "@/navigation/full-screen"
import { useForeground } from "~/terminal/use-foreground"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { screenChoices, useScreenChoice, type ScreenKind } from "~/ui/screen-choices"

export const CHOICES_KEY = "caudra.full-screen"
const EXIT_MARGIN_DP = 8

const choices = screenChoices(CHOICES_KEY, "full screen")
/** Whether each kind of screen opens in full screen on this device. */
export const fullScreenChoices = choices.store
export const chooseFullScreen = choices.choose

let barHolders = 0
let barsHidden = false

export function useFullScreenChoice(kind: ScreenKind): boolean {
  return useScreenChoice(fullScreenChoices(), kind)
}

/** Hides the system bars while any shown full screen holds them, once the effects of a navigation settle, so a
 * full screen that opens over another keeps them hidden. A swipe from the edge shows them for a moment, over the
 * content and without changing the insets. */
function holdBars(): () => void {
  barHolders++
  queueMicrotask(applyBars)
  return () => {
    barHolders--
    queueMicrotask(applyBars)
  }
}

function applyBars() {
  const hidden = barHolders > 0
  if (hidden === barsHidden) return
  barsHidden = hidden
  StatusBar.setHidden(hidden)
  if (Platform.OS === "android") NavigationBar.setHidden(hidden)
}

/**
 * A screen of `kind` in full screen or not. It opens as the device last chose for the kind, and `enter` and
 * `exit` change that choice. `leave` takes only this screen out of full screen, as Back does.
 */
export function useFullScreen(kind: ScreenKind) {
  const [full, setFull] = useState(() => fullScreenChoices().getState()[kind])
  const choose = useCallback(
    (next: boolean) => {
      setFull(next)
      chooseFullScreen(kind, next)
    },
    [kind]
  )
  return {
    full,
    enter: useCallback(() => choose(true), [choose]),
    exit: useCallback(() => choose(false), [choose]),
    leave: useCallback(() => setFull(false), []),
  }
}

/** Keeps a full screen's content clear of side display cutouts, which cut through every row in landscape. Its top
 * reaches the screen's edge, under a camera there. */
export function fullScreenPadding(full: boolean, insets: EdgeInsets): ViewStyle | null {
  return full ? { paddingLeft: insets.left, paddingRight: insets.right } : null
}

/**
 * What a screen in full screen adds: the system bars hidden while it shows, Back taking it out of full screen
 * before it leaves the screen, unless the screen takes Back itself and passes no `onBack`, and a button in the top
 * corner, clear of display cutouts, to exit, after the screen's own `actions` that its hidden header would show.
 */
export function FullScreenExit({ onExit, onBack, actions }: { onExit: () => void; onBack?: () => void; actions?: ReactNode }) {
  const foreground = useForeground()
  const shown = useIsFocused() && foreground
  const insets = useSafeAreaInsets()

  useEffect(() => (shown ? holdBars() : undefined), [shown])

  useEffect(() => {
    if (!shown || onBack === undefined) return
    const subscription = BackHandler.addEventListener("hardwareBackPress", () => {
      onBack()
      return true
    })
    return () => subscription.remove()
  }, [shown, onBack])

  // An absolute view ignores the parent's padding, so it takes the insets itself.
  return (
    <View className="absolute flex-row rounded-md bg-background/80" style={{ top: insets.top + EXIT_MARGIN_DP, right: insets.right + EXIT_MARGIN_DP }}>
      {actions}
      <IconButton testID="full-screen-exit" icon={icons.exitFullScreen} label={EXIT_FULL_SCREEN} onPress={onExit} />
    </View>
  )
}
