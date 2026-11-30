import { useLayoutEffect, useState } from "react"
import { AppState, Text } from "react-native"

import { createClock, formatElapsed, type Clock as ClockApi } from "@/chat/clock"

const BACKGROUND = "background"

let shared: ClockApi | null = null

/** The app's one clock: one timer for every clock on screen, stopped while the app is in the background. */
function appClock(): ClockApi {
  shared ??= createClock({
    now: () => Date.now(),
    every: (tick, ms) => {
      const timer = setInterval(tick, ms)
      return () => clearInterval(timer)
    },
    hidden: () => AppState.currentState === BACKGROUND,
    onVisibility: (changed) => void AppState.addEventListener("change", changed),
  })
  return shared
}

/** How long it is since `since`, as `format` says it, kept current by the app's clock: only this leaf draws again as it ticks. */
export function Clock({
  since,
  prefix,
  format = formatElapsed,
  testID = "clock",
  className = "text-xs text-muted-foreground",
}: {
  since: number
  prefix?: string
  format?: (ms: number) => string
  testID?: string
  className?: string
}) {
  const [text, setText] = useState(() => format(Math.max(0, Date.now() - since)))
  useLayoutEffect(() => {
    const leaf = {
      get textContent() {
        return null
      },
      set textContent(value: string | null) {
        if (value !== null) setText(value)
      },
    }
    return appClock().watch(leaf, since, format)
  }, [since, format])
  return (
    <Text testID={testID} className={className}>
      {prefix}
      {text}
    </Text>
  )
}
