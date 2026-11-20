import type { ComponentProps } from "react"
import { Stack } from "expo-router"

import { useFullScreenChoice } from "~/ui/full-screen"

export const CHAT_SCREEN = "n/[node]/s/[session]"
export const TERMINAL_SCREEN = "terminal/[node]/[id]"

/**
 * The app's screens. A chat or a terminal saved as full screen opens without a header, so none shows while the screen
 * still waits for its server and has set no options of its own.
 */
export function AppStack({ screenOptions }: Pick<ComponentProps<typeof Stack>, "screenOptions">) {
  const chat = useFullScreenChoice("chat")
  const terminal = useFullScreenChoice("terminal")
  return (
    <Stack screenOptions={screenOptions}>
      <Stack.Screen name={CHAT_SCREEN} options={{ headerShown: !chat }} />
      <Stack.Screen name={TERMINAL_SCREEN} options={{ headerShown: !terminal }} />
    </Stack>
  )
}
