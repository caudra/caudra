import { Stack } from "expo-router"

import { Devices } from "~/servers/devices"
import { ServerScreen } from "~/servers/server-screen"

const TITLE = "Devices"

export default function DevicesScreen() {
  return (
    <ServerScreen>
      {() => (
        <>
          <Stack.Screen options={{ title: TITLE }} />
          <Devices />
        </>
      )}
    </ServerScreen>
  )
}
