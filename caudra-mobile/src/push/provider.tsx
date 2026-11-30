import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from "react"
import { AppState, Modal, PermissionsAndroid, Platform, Text, View } from "react-native"
import Constants from "expo-constants"
import { router, useRootNavigationState } from "expo-router"
import { useStore } from "zustand"
import { createStore } from "zustand/vanilla"

import type { Send } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { pushTarget } from "@/push/route"
import type { AppStore } from "@/store"
import { HOME_ROUTE, pushHref, SETTINGS_ROUTE } from "~/navigation/routes"
import { apnsEnvironment, apnsSubscriber } from "~/push/apns"
import { ChannelList } from "~/push/channel-list"
import { ASK, defaultChannel, subscriptionKind } from "~/push/channels"
import { createLive, within, type Live } from "~/push/live"
import { createRegistration, VAPID_PATH, type Registration, type RegistrationDeps } from "~/push/registration"
import type { Registry } from "~/servers/registry"
import { Button } from "~/ui/button"
import { applePush, push, type LiveSettings, type OpenedNotification, type PromotionStatus, type PushChannel } from "../../modules/push"

const NOTIFICATION_PERMISSION_API = 33
/** The live payload schema the Android card renders. */
const LIVE_SCHEMA = 1
const NO_LIVE_SETTINGS: LiveSettings = { followTurns: false, countsOnly: false }
const PUSH_CHECK_TIMEOUT_MS = 15_000
const NOT_PROVIDED = "usePush needs a PushProvider"
const SERVER_REMOVED = "This server is no longer paired."
const EXPLAIN_TITLE = "Get session notifications?"
const EXPLAIN_BODY = Platform.select({
  ios: "Caudra can notify you when a session needs an answer or finishes while you are away. iOS will ask for permission. Notification content is encrypted before it leaves your server.",
  default: "Caudra can notify you when a session needs an answer or finishes while you are away. Android will ask for permission, then may ask you to choose a push service. Notification content is encrypted before it leaves your server.",
})
const ONLINE = "online"
/** Pages a notification may open besides a chat: the home for a digest, the settings for a test. */
const PAGES = [HOME_ROUTE, SETTINGS_ROUTE] as const
const CONTINUE = "Continue"
const NOT_NOW = "Not now"
const CHOOSE_TITLE = "Choose a push service"
const CHOOSE_BODY = "More than one push service is installed. Caudra delivers notifications through the one you choose. Settings can change it later."

/** The module that reports tapped notifications on this platform. */
const notifications = push ?? applePush

/** What the phone lets push do: post notifications, and on Android through which push channel. */
interface PushDevice {
  allowed: boolean
  channels: PushChannel[]
  /** The saved channel, while the phone still offers it. */
  channel: PushChannel | null
  promotion: PromotionStatus
}

/** Whether push can register: `no-channel` when the phone offers no push service at all. */
type Readiness = "ready" | "blocked" | "no-channel"

function readDevice(): PushDevice {
  const channels = push?.channels() ?? []
  return {
    allowed: !!push?.notificationsAllowed(),
    channels,
    channel: channels.find((item) => item.saved) ?? null,
    promotion: push?.promotionStatus() ?? "unsupported",
  }
}

/** How server `id` asks this platform's push service for a subscription. */
function platformDeps(id: string): Omit<RegistrationDeps, "storage" | "request"> {
  if (applePush) return apnsSubscriber(applePush, id, apnsEnvironment(Constants.expoConfig?.extra?.apnsEnvironment), fetch)
  const native = push
  return {
    register: (key) => push?.registerInstance(key, id),
    unregister: () => push?.unregisterInstance(id),
    subscription: () => push?.subscriptionFor(id) ?? null,
    kind: () => subscriptionKind(readDevice().channel),
    live: LIVE_SCHEMA,
    alerts: native ? {
      read: () => native.alertLedger(id),
      seed: (generation, cursor) => native.seedAlerts(id, generation, cursor),
      seen: (generation, cursor) => native.seenAlerts(id, generation, cursor),
    } : undefined,
  }
}

export function createPushManager(registry: Registry, requestFor: (id: string) => Send | undefined) {
  const registrations = new Map<string, Registration>()
  const lives = new Map<string, Live>()
  const device = createStore<PushDevice>(readDevice)
  const liveSettings = createStore<LiveSettings>(() => push?.liveSettings() ?? NO_LIVE_SETTINGS)
  let choosing: Promise<Readiness> | null = null
  /** The channels the user picks among, while the app asks. */
  const asking = createStore<PushChannel[] | null>(() => null)
  /** The last test probe that arrived while JavaScript ran. */
  const probes = createStore<{ instance: string; probe: string } | null>(() => null)
  let answer: ((id: string | null) => void) | null = null
  const launched = notifications?.takeOpenedNotification() ?? null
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

  /** Server `id`'s live card follows; null where the phone shows no live card. */
  function live(id: string): Live | null {
    if (!push) return null
    let found = lives.get(id)
    if (!found) {
      found = createLive({ instance: id, request: request(id), native: push })
      lives.set(id, found)
    }
    return found
  }

  function sendsLive(id: string): boolean {
    return !!push && registration(id).state.getState().enabled === true
  }

  function readAgain() {
    if (!applePush) device.setState(readDevice())
    else void applePush.notificationsAllowed().then((allowed) => device.setState({ allowed }), (error: unknown) => console.warn("Caudra could not read the notification permission", error))
  }

  function askChannel(channels: PushChannel[]): Promise<string | null> {
    answer?.(null)
    asking.setState(channels, true)
    return new Promise((resolve) => {
      answer = (id) => {
        answer = null
        asking.setState(null, true)
        resolve(id)
      }
    })
  }

  /** Saves the default channel, asking when several distributors are installed and none is saved. */
  async function chooseChannel(): Promise<Readiness> {
    if (!push) return "no-channel"
    const channels = push.channels()
    const choice = defaultChannel(channels)
    if (choice === null) return "no-channel"
    const id = choice === ASK ? await askChannel(channels) : choice.id
    if (id === null) return "blocked"
    if (!channels.find((channel) => channel.id === id)?.saved) push.useChannel(id)
    return "ready"
  }

  async function prepare(ask: boolean): Promise<Readiness> {
    if (applePush) {
      try {
        return await (ask ? applePush.requestPermission() : applePush.notificationsAllowed()) ? "ready" : "blocked"
      } finally {
        readAgain()
      }
    }
    if (!push) return "blocked"
    if (ask && Platform.OS === "android" && Number(Platform.Version) >= NOTIFICATION_PERMISSION_API) {
      await PermissionsAndroid.request(PermissionsAndroid.PERMISSIONS.POST_NOTIFICATIONS)
    }
    try {
      if (!push.notificationsAllowed()) return "blocked"
      choosing ??= chooseChannel().finally(() => { choosing = null })
      return await choosing
    } finally {
      readAgain()
    }
  }

  return {
    device,
    asking,
    probes,
    /** The tapped notification that started this process, which the provider opens and the last screen yields to. */
    launched,
    /** Answers the channel question: the chosen id, or null for none. */
    answerChannel(id: string | null) {
      answer?.(id)
    },
    readAgain,
    registration,
    live,
    liveSettings,
    setLiveSettings(next: LiveSettings) {
      push?.setLiveSettings(next.followTurns, next.countsOnly)
      liveSettings.setState(next)
    },
    /** Follows a turn this phone starts, waiting a little so the server knows before the prompt arrives. */
    async followTurn(id: string, node: string, session: string) {
      const follows = live(id)
      if (follows && liveSettings.getState().followTurns && sendsLive(id)) await within(follows.follow(node, session))
    },
    /** Sends the unfollows of dismissed cards still queued, and drops those of servers no longer paired. */
    flushUnfollows() {
      if (!push) return
      const paired = new Set(registry.state.getState().servers.map(({ id }) => id))
      const pending = push.pendingUnfollows()
      for (const { instance, node, session, gen } of pending) {
        if (!paired.has(instance)) push.acknowledgeUnfollow(instance, node, session, gen)
      }
      for (const id of paired) {
        const mine = pending.filter((item) => item.instance === id)
        if (mine.length > 0) void live(id)?.flush(mine)
      }
    },
    /** Drops the follows server `id` no longer holds, as after it restarted. */
    syncLive(id: string) {
      if (sendsLive(id)) void live(id)?.reconcile().catch((error: unknown) => console.warn("Caudra could not check its live cards", error))
    },
    /** Marks server `id`'s alerts as handled while the app shows that server, so a later catch-up posts none of them. */
    caughtUp(id: string) {
      const item = registration(id)
      if (item.state.getState().status === "on") void item.acknowledge().catch((error: unknown) => console.warn("Caudra could not read the server's missed alerts", error))
    },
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
      const readiness: Readiness = enabled ? await prepare(true).catch((error: unknown) => {
        console.warn("Caudra could not ask for notifications", error)
        return "blocked" as const
      }) : "blocked"
      const item = registration(id)
      await item.setEnabled(enabled, readiness === "ready")
      if (enabled && readiness === "no-channel") item.noChannel()
      await registry.flush()
    },
    async start(id: string) {
      const item = registration(id)
      try {
        const readiness = item.state.getState().enabled ? await prepare(false) : "ready"
        if (readiness === "ready") await item.start()
        else if (readiness === "no-channel") item.noChannel()
        else item.permissionDenied()
      } catch (error) {
        item.failed(errorMessage(error))
      }
    },
    forget(id: string) {
      void registration(id).forget()
      registrations.delete(id)
      lives.delete(id)
    },
    /** Moves every enabled server's subscription to channel `id`. */
    async changeChannel(id: string) {
      if (!push || device.getState().channel?.id === id) return
      const enabled = registry.state.getState().servers.map(({ id }) => registration(id)).filter((item) => item.state.getState().enabled)
      await Promise.all(enabled.map((item) => item.resetDistributor()))
      push.useChannel(id)
      readAgain()
      await Promise.all(enabled.map((item) => item.start()))
    },
  }
}

export type PushManager = ReturnType<typeof createPushManager>
const PushContext = createContext<PushManager | null>(null)

export function usePush(): PushManager {
  const manager = useContext(PushContext)
  if (!manager) throw new Error(NOT_PROVIDED)
  return manager
}

/** `shown` is the store of the server shown, whose reconnect sends the unfollows a lost connection left queued. */
export function PushProvider({ manager, registry, show, shown, children }: { manager: PushManager; registry: Registry; show: (id: string) => void; shown?: AppStore | null; children: ReactNode }) {
  const servers = useStore(registry.state, (state) => state.servers)
  const activeId = useStore(registry.state, (state) => state.activeId)
  const navigation = useRootNavigationState()
  const [opened, setOpened] = useState<OpenedNotification | null>(manager.launched)
  const [explain, setExplain] = useState<string[]>([])
  const [busy, setBusy] = useState(false)
  const initialized = useRef(new Set<string>())
  const asking = useStore(manager.asking)

  useEffect(() => {
    if (!notifications) return
    const paired = (id: string) => registry.state.getState().servers.some((server) => server.id === id)
    const subscription = notifications.addListener("onPushEvent", (event) => {
      if (!paired(event.instance)) return
      if (event.type === "opened") {
        setOpened(notifications.takeOpenedNotification() ?? event)
        return
      }
      if (event.type === "probe") {
        manager.probes.setState({ instance: event.instance, probe: event.probe }, true)
        return
      }
      if (event.type === "unfollowed" || event.type === "followEnded") {
        manager.live(event.instance)?.ended(event.node, event.session, event.gen)
        if (event.type === "unfollowed") manager.flushUnfollows()
        return
      }
      const item = manager.registration(event.instance)
      if (event.type === "registered") void item.registered(event)
      else if (event.type === "unregistered") void item.unregistered()
      else {
        push?.takeFailure(event.instance)
        item.failed(event.reason)
      }
    })
    const waiting = notifications.takeOpenedNotification()
    if (waiting) setOpened(waiting)
    for (const id of push?.takeUnregistered() ?? []) {
      if (paired(id)) void manager.registration(id).unregistered()
    }
    manager.flushUnfollows()
    const lifecycle = AppState.addEventListener("change", (state) => {
      if (state !== "active") return
      const pending = notifications.takeOpenedNotification()
      if (pending) setOpened(pending)
      manager.readAgain()
      manager.flushUnfollows()
      for (const { id } of registry.state.getState().servers) {
        manager.syncLive(id)
        const failure = push?.takeFailure(id)
        if (failure) manager.registration(id).failed(failure)
      }
      const shownId = registry.state.getState().activeId
      if (shownId) manager.caughtUp(shownId)
    })
    return () => { subscription.remove(); lifecycle.remove() }
  }, [manager, registry])

  useEffect(() => {
    if (!activeId) return
    push?.showServer(activeId)
    manager.caughtUp(activeId)
    return () => push?.showServer(null)
  }, [manager, activeId])

  useEffect(() => shown?.subscribe((state, previous) => {
    if (state.connection === ONLINE && previous.connection !== ONLINE) manager.flushUnfollows()
  }), [manager, shown])

  useEffect(() => {
    if (!notifications) return
    const paired = (id: string) => registry.state.getState().servers.some((server) => server.id === id)
    for (const { id } of servers.filter((server) => !initialized.current.has(server.id))) {
      initialized.current.add(id)
      if (manager.registration(id).state.getState().enabled !== null) void manager.start(id).then(() => manager.syncLive(id))
      else void manager.sendsPush(id).then((sends) => { if (sends && paired(id)) setExplain((current) => [...current, id]) })
    }
    setExplain((current) => current.filter(paired))
  }, [manager, registry, servers])

  useEffect(() => {
    if (!opened || !navigation?.key) return
    if (!servers.some(({ id }) => id === opened.instance)) { setOpened(null); return }
    const target = pushTarget(opened.path)
    const page = target ? pushHref(target) : PAGES.find((path) => path === opened.path)
    if (page === undefined) { setOpened(null); return }
    if (activeId !== opened.instance) { show(opened.instance); return }
    setOpened(null)
    router.navigate(page)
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
            <Button testID="push-explainer-enable" tone="primary" label={CONTINUE} busy={busy} onPress={() => void answer(true)} />
            <Button testID="push-explainer-later" tone="ghost" label={NOT_NOW} disabled={busy} onPress={() => void answer(false)} />
          </View>
        </View>
      </Modal>
      <Modal visible={asking !== null} transparent animationType="fade" onRequestClose={() => manager.answerChannel(null)}>
        <View className="flex-1 justify-center bg-background/80 p-6">
          <View testID="push-channel-picker" className="gap-4 rounded-xl border border-border bg-background p-6">
            <Text className="text-xl font-semibold text-foreground">{CHOOSE_TITLE}</Text>
            <Text className="text-foreground">{CHOOSE_BODY}</Text>
            <ChannelList channels={asking ?? []} onChoose={(id) => manager.answerChannel(id)} />
            <Button testID="push-channel-later" tone="ghost" label={NOT_NOW} onPress={() => manager.answerChannel(null)} />
          </View>
        </View>
      </Modal>
    </PushContext.Provider>
  )
}
