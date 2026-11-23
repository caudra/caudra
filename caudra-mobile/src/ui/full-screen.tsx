import { useCallback, useEffect, useState } from "react"
import { BackHandler, Platform, View, type ViewStyle } from "react-native"
import { NavigationBar } from "expo-navigation-bar"
import { useIsFocused } from "expo-router"
import * as SecureStore from "expo-secure-store"
import { StatusBar } from "expo-status-bar"
import { useSafeAreaInsets, type EdgeInsets } from "react-native-safe-area-context"
import { z } from "zod"
import { useStore } from "zustand"
import { createStore, type StoreApi } from "zustand/vanilla"

import { EXIT_FULL_SCREEN } from "@/navigation/full-screen"
import { useForeground } from "~/terminal/use-foreground"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

export const CHOICES_KEY = "caudra.full-screen"
const EXIT_MARGIN_DP = 8
const choicesSchema = z.object({ terminal: z.boolean(), chat: z.boolean() })
const WINDOWED: FullScreenChoices = { terminal: false, chat: false }

/** Whether each kind of screen opens in full screen on this device. */
export type FullScreenChoices = z.output<typeof choicesSchema>
export type FullScreenKind = keyof FullScreenChoices

let choices: StoreApi<FullScreenChoices> | null = null
let barHolders = 0
let barsHidden = false

function storedChoices(): FullScreenChoices {
  try {
    const text = SecureStore.getItem(CHOICES_KEY)
    return text === null ? WINDOWED : choicesSchema.parse(JSON.parse(text))
  } catch (error) {
    console.warn("Caudra could not read the full screen choices", error)
    return WINDOWED
  }
}

/** The device's full screen choices, read once on first use. */
export function fullScreenChoices(): StoreApi<FullScreenChoices> {
  choices ??= createStore(storedChoices)
  return choices
}

export function chooseFullScreen(kind: FullScreenKind, full: boolean) {
  const store = fullScreenChoices()
  store.setState({ [kind]: full })
  SecureStore.setItemAsync(CHOICES_KEY, JSON.stringify(store.getState())).catch((error: unknown) =>
    console.warn("Caudra could not save the full screen choices", error)
  )
}

export function useFullScreenChoice(kind: FullScreenKind): boolean {
  return useStore(fullScreenChoices(), (state) => state[kind])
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
export function useFullScreen(kind: FullScreenKind) {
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
 * before it leaves the screen, and a button in the top corner, clear of display cutouts, to exit.
 */
export function FullScreenExit({ onExit, onBack }: { onExit: () => void; onBack: () => void }) {
  const foreground = useForeground()
  const shown = useIsFocused() && foreground
  const insets = useSafeAreaInsets()

  useEffect(() => (shown ? holdBars() : undefined), [shown])

  useEffect(() => {
    if (!shown) return
    const subscription = BackHandler.addEventListener("hardwareBackPress", () => {
      onBack()
      return true
    })
    return () => subscription.remove()
  }, [shown, onBack])

  // An absolute view ignores the parent's padding, so it takes the insets itself.
  return (
    <View className="absolute rounded-md bg-background/80" style={{ top: insets.top + EXIT_MARGIN_DP, right: insets.right + EXIT_MARGIN_DP }}>
      <IconButton testID="full-screen-exit" icon={icons.exitFullScreen} label={EXIT_FULL_SCREEN} onPress={onExit} />
    </View>
  )
}
