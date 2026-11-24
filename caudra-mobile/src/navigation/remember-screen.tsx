import { useEffect, useState } from "react"
import { router, useIsFocused, usePathname, useRootNavigationState } from "expo-router"
import { useStore } from "zustand"

import { lastScreenHref, type LastScreen } from "~/navigation/last-screen"
import { dropLastScreen, keepLastScreen, takeLaunchScreen } from "~/navigation/last-screen-store"
import { HOME_ROUTE } from "~/navigation/routes"
import type { Registry } from "~/servers/registry"
import { useForeground } from "~/terminal/use-foreground"

/**
 * Keeps `screen` as the one a cold start reopens while it has focus in the foreground, and drops it once the screen
 * closes. Screens opened over it keep it. Null keeps none, as home does.
 */
export function useLastScreen(screen: LastScreen | null) {
  const focused = useIsFocused()
  const foreground = useForeground()
  const text = screen === null ? null : JSON.stringify(screen)

  useEffect(() => {
    if (focused && foreground) keepLastScreen(text)
  }, [focused, foreground, text])

  useEffect(() => () => {
    if (text !== null) dropLastScreen(text)
  }, [text])
}

/**
 * Reopens, once per process, the chat or terminal shown when the app last left the foreground, over home so Back
 * returns there. It yields to a launch that opens a page of its own (`opensElsewhere`, or a link the app started on),
 * and to a server no longer paired.
 */
export function LastScreenOpener({ registry, show, opensElsewhere }: { registry: Registry; show: (id: string) => void; opensElsewhere: Promise<boolean> }) {
  const navigation = useRootNavigationState()
  const pathname = usePathname()
  const servers = useStore(registry.state, (state) => state.servers)
  const activeId = useStore(registry.state, (state) => state.activeId)
  const [screen, setScreen] = useState<LastScreen | null>(null)

  useEffect(() => {
    let current = true
    void opensElsewhere.then((elsewhere) => {
      if (!current) return
      const taken = takeLaunchScreen()
      if (!elsewhere) setScreen(taken)
    })
    return () => {
      current = false
    }
  }, [opensElsewhere])

  useEffect(() => {
    if (screen === null || !navigation?.key) return
    if (pathname !== HOME_ROUTE || !servers.some(({ id }) => id === screen.server)) {
      setScreen(null)
      return
    }
    if (activeId !== screen.server) {
      show(screen.server)
      return
    }
    setScreen(null)
    router.navigate(lastScreenHref(screen))
  }, [screen, navigation?.key, pathname, servers, activeId, show])

  return null
}
