import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from "react"
import { AppState, Modal, PermissionsAndroid, Platform, Pressable, Text, View } from "react-native"
import Constants from "expo-constants"
import { router, useRootNavigationState } from "expo-router"
import { useStore } from "zustand"
import { createStore } from "zustand/vanilla"

import type { Send } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { chatHref, SETTINGS_ROUTE } from "~/navigation/routes"
import { apnsEnvironment, apnsSubscriber } from "~/push/apns"
import { createRegistration, VAPID_PATH, type Registration, type RegistrationDeps } from "~/push/registration"
import { parsePushRoute } from "~/push/route"
import type { Registry } from "~/servers/registry"
import { applePush, push, type Distributor, type OpenedNotification } from "../../modules/push"

const NOTIFICATION_PERMISSION_API = 33
const PUSH_CHECK_TIMEOUT_MS = 15_000
const NOT_PROVIDED = "usePush needs a PushProvider"
const SERVER_REMOVED = "This server is no longer paired."
const EXPLAIN_TITLE = "Get session notifications?"
const EXPLAIN_BODY = Platform.select({
  ios: "Caudra can notify you when a session needs an answer or finishes while you are away. iOS will ask for permission. Notification content is encrypted before it leaves your server.",
  default: "Caudra can notify you when a session needs an answer or finishes while you are away. Android will ask for permission, then may ask you to choose a push service. Notification content is encrypted before it leaves your server.",
})
const CONTINUE = "Continue"
const NOT_NOW = "Not now"

/** The module that reports tapped notifications on this platform. */
const notifications = push ?? applePush

/** What the phone lets push do: post notifications, and on Android through which push service. */
interface PushDevice {
  allowed: boolean
  service: Distributor | null
}

function readDevice(): PushDevice {
  return { allowed: !!push?.notificationsAllowed(), service: push?.distributors().find((item) => item.saved) ?? null }
}

/** How server `id` asks this platform's push service for a subscription. */
function platformDeps(id: string): Omit<RegistrationDeps, "storage" | "request"> {
  if (applePush) return apnsSubscriber(applePush, id, apnsEnvironment(Constants.expoConfig?.extra?.apnsEnvironment), fetch)
  return {
    register: (key) => push?.registerInstance(key, id),
    unregister: () => push?.unregisterInstance(id),
    subscription: () => push?.subscriptionFor(id) ?? null,
    kind: () => readDevice().service?.embedded ? "fcm" : "unifiedpush",
  }
}

export function createPushManager(registry: Registry, requestFor: (id: string) => Send | undefined) {
  const registrations = new Map<string, Registration>()
  const device = createStore<PushDevice>(readDevice)
  let distributor: Promise<string | null> | null = null
  if (applePush) readAgain()

  function request(id: string): Send {
    return requestFor(id) ?? (() => Promise.reject(new Error(SERVER_REMOVED)))
  }

  function registration(id: string) {
    let found = registrations.get(id)
    if (found) return found
    found = createRegistration({
      storage: registry.storageFor(id),
      request: request(id),
      ...platformDeps(id),
    })
    registrations.set(id, found)
    return found
  }

  function readAgain() {
    if (!applePush) device.setState(readDevice())
    else void applePush.notificationsAllowed().then((allowed) => device.setState({ allowed }), (error: unknown) => console.warn("Caudra could not read the notification permission", error))
  }

  async function prepare(ask: boolean) {
    if (applePush) {
      try {
        return await (ask ? applePush.requestPermission() : applePush.notificationsAllowed())
      } finally {
        readAgain()
      }
    }
    if (!push) return false
    if (ask && Platform.OS === "android" && Number(Platform.Version) >= NOTIFICATION_PERMISSION_API) {
      await PermissionsAndroid.request(PermissionsAndroid.PERMISSIONS.POST_NOTIFICATIONS)
    }
    try {
      if (!push.notificationsAllowed()) return false
      distributor ??= push.useCurrentOrDefaultDistributor().finally(() => { distributor = null })
      return (await distributor) !== null
    } finally {
      readAgain()
    }
  }

  return {
    device,
    readAgain,
    registration,
    /** Whether server `id` sends push: it answers with its push key only then. */
    async sendsPush(id: string) {
      try {
        await request(id)(VAPID_PATH, { signal: AbortSignal.timeout(PUSH_CHECK_TIMEOUT_MS) })
        return true
      } catch {
        return false
      }
    },
    async enable(id: string, enabled: boolean) {
      const permitted = enabled && await prepare(true).catch((error: unknown) => {
        console.warn("Caudra could not ask for notifications", error)
        return false
      })
      await registration(id).setEnabled(enabled, permitted)
      await registry.flush()
    },
    async start(id: string) {
      const item = registration(id)
      try {
        if (!item.state.getState().enabled || await prepare(false)) await item.start()
        else item.permissionDenied()
      } catch (error) {
        item.failed(errorMessage(error))
      }
    },
    forget(id: string) {
      void registration(id).forget()
      registrations.delete(id)
    },
    async changeService() {
      const selected = await push?.pickDistributor()
      if (!push || !selected) return
      const enabled = registry.state.getState().servers.map(({ id }) => registration(id)).filter((item) => item.state.getState().enabled)
      await Promise.all(enabled.map((item) => item.resetDistributor()))
      push.useDistributor(selected)
      readAgain()
      await Promise.all(enabled.map((item) => item.start()))
    },
  }
}

type PushManager = ReturnType<typeof createPushManager>
const PushContext = createContext<PushManager | null>(null)

export function usePush(): PushManager {
  const manager = useContext(PushContext)
  if (!manager) throw new Error(NOT_PROVIDED)
  return manager
}

export function PushProvider({ manager, registry, show, children }: { manager: PushManager; registry: Registry; show: (id: string) => void; children: ReactNode }) {
  const servers = useStore(registry.state, (state) => state.servers)
  const activeId = useStore(registry.state, (state) => state.activeId)
  const navigation = useRootNavigationState()
  const [opened, setOpened] = useState<OpenedNotification | null>(null)
  const [explain, setExplain] = useState<string[]>([])
  const [busy, setBusy] = useState(false)
  const initialized = useRef(new Set<string>())

  useEffect(() => {
    if (!notifications) return
    const paired = (id: string) => registry.state.getState().servers.some((server) => server.id === id)
    const subscription = notifications.addListener("onPushEvent", (event) => {
      if (!paired(event.instance)) return
      if (event.type === "opened") {
        setOpened(notifications.takeOpenedNotification() ?? event)
        return
      }
      const item = manager.registration(event.instance)
      if (event.type === "registered") void item.registered(event)
      else if (event.type === "unregistered") void item.unregistered()
      else item.failed(event.reason)
    })
    setOpened(notifications.takeOpenedNotification())
    for (const id of push?.takeUnregistered() ?? []) {
      if (paired(id)) void manager.registration(id).unregistered()
    }
    const lifecycle = AppState.addEventListener("change", (state) => {
      if (state !== "active") return
      const pending = notifications.takeOpenedNotification()
      if (pending) setOpened(pending)
      manager.readAgain()
    })
    return () => { subscription.remove(); lifecycle.remove() }
  }, [manager, registry])

  useEffect(() => {
    if (!notifications) return
    const paired = (id: string) => registry.state.getState().servers.some((server) => server.id === id)
    for (const { id } of servers.filter((server) => !initialized.current.has(server.id))) {
      initialized.current.add(id)
      if (manager.registration(id).state.getState().enabled !== null) void manager.start(id)
      else void manager.sendsPush(id).then((sends) => { if (sends && paired(id)) setExplain((current) => [...current, id]) })
    }
    setExplain((current) => current.filter(paired))
  }, [manager, registry, servers])

  useEffect(() => {
    if (!opened || !navigation?.key) return
    if (!servers.some(({ id }) => id === opened.instance)) { setOpened(null); return }
    const route = parsePushRoute(opened.path)
    if (!route && opened.path !== SETTINGS_ROUTE) { setOpened(null); return }
    if (activeId !== opened.instance) { show(opened.instance); return }
    setOpened(null)
    router.push(route ? chatHref(route.node, route.session) : SETTINGS_ROUTE)
  }, [opened, navigation?.key, activeId, servers, show])

  async function answer(enabled: boolean) {
    setBusy(true)
    for (const id of explain) await manager.enable(id, enabled)
    setExplain([])
    setBusy(false)
  }

  return (
    <PushContext.Provider value={manager}>
      {children}
      <Modal visible={explain.length > 0} transparent animationType="fade" onRequestClose={() => { if (!busy) void answer(false) }}>
        <View className="flex-1 justify-center bg-background/80 p-6">
          <View className="gap-4 rounded-xl border border-border bg-background p-6">
            <Text className="text-xl font-semibold text-foreground">{EXPLAIN_TITLE}</Text>
            <Text className="text-foreground">{EXPLAIN_BODY}</Text>
            <Text className="text-muted-foreground">{servers.filter(({ id }) => explain.includes(id)).map(({ name }) => name).join(", ")}</Text>
            <Pressable testID="push-explainer-enable" disabled={busy} onPress={() => void answer(true)} className="rounded-md bg-primary p-3">
              <Text className="text-center text-primary-foreground">{CONTINUE}</Text>
            </Pressable>
            <Pressable testID="push-explainer-later" disabled={busy} onPress={() => void answer(false)} className="p-3">
              <Text className="text-center text-muted-foreground">{NOT_NOW}</Text>
            </Pressable>
          </View>
        </View>
      </Modal>
    </PushContext.Provider>
  )
}
