import "~/runtime/known-cycles"
import "~/runtime/polyfills"
import "../global.css"

import { Suspense, use } from "react"
import { KeyboardProvider } from "react-native-keyboard-controller"
import { useCSSVariable } from "uniwind"

import { offerNativeSockets } from "@/transport/socket"
import { IntentsInbox } from "~/intents/inbox"
import { AppStack } from "~/navigation/app-stack"
import { loadRegistry } from "~/servers/registry"
import { ServersProvider } from "~/servers/provider"
import { openQuicSocket } from "~/servers/quic"

export { ErrorBoundary } from "expo-router"

const registryLoad = loadRegistry()
offerNativeSockets(openQuicSocket)
const BACKGROUND = "--background"
const FOREGROUND = "--foreground"

/** The native header in the web's theme colours, which follow the system's light or dark. */
function useHeaderOptions() {
  const background = String(useCSSVariable(BACKGROUND))
  const foreground = String(useCSSVariable(FOREGROUND))
  return {
    headerStyle: { backgroundColor: background },
    headerTintColor: foreground,
    headerTitleStyle: { color: foreground },
    contentStyle: { backgroundColor: background },
  }
}

function Servers() {
  return (
    <ServersProvider registry={use(registryLoad)}>
      <AppStack screenOptions={useHeaderOptions()} />
      <IntentsInbox />
    </ServersProvider>
  )
}

export default function RootLayout() {
  return (
    <KeyboardProvider>
      <Suspense fallback={null}>
        <Servers />
      </Suspense>
    </KeyboardProvider>
  )
}
