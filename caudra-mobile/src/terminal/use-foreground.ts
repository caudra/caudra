import { useEffect, useState } from "react"
import { AppState, type AppStateStatus } from "react-native"

const BACKGROUND: AppStateStatus = "background"

/** Whether the app is in the foreground, so a screen can close its sockets while it is not. */
export function useForeground(): boolean {
  const [foreground, setForeground] = useState(AppState.currentState !== BACKGROUND)
  useEffect(() => {
    const subscription = AppState.addEventListener("change", (state) => setForeground(state !== BACKGROUND))
    // The app may have gone to the background between the first render and this subscription.
    setForeground(AppState.currentState !== BACKGROUND)
    return () => subscription.remove()
  }, [])
  return foreground
}
