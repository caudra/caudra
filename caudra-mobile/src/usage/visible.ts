import { useEffect, useState } from "react"
import { AppState } from "react-native"
import { useIsFocused } from "expo-router"

const BACKGROUND = "background"

/** Whether the screen is focused and the app in front: a screen under another or a backgrounded app polls nothing. */
export function useVisible(): boolean {
  const focused = useIsFocused()
  const [foreground, setForeground] = useState(AppState.currentState !== BACKGROUND)
  useEffect(() => {
    const subscription = AppState.addEventListener("change", (state) => setForeground(state !== BACKGROUND))
    return () => subscription.remove()
  }, [])
  return focused && foreground
}
