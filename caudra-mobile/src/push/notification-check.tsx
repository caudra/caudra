import type { LucideIcon } from "lucide-react-native"
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react"
import { ActivityIndicator, AppState, Linking, ScrollView, Text, View } from "react-native"
import { randomUUID } from "expo-crypto"
import { useStore } from "zustand"

import { errorMessage } from "@/lib/error-message"
import { ChannelList } from "~/push/channel-list"
import { type CheckDeps, type Fix, runCheck, STEP_TITLES, STEPS, type StepName, type StepResult, type StepState, WAITING } from "~/push/check"
import { usePush, type PushManager } from "~/push/provider"
import type { Registration, RegistrationState } from "~/push/registration"
import { useBottomInset } from "~/ui/bottom-inset"
import { Button } from "~/ui/button"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"
import { push } from "../../modules/push"

/** How long the check waits for a registration under way to finish. */
const REGISTRATION_WAIT_MS = 30_000
const RUN_AGAIN = "Run again"
const CHECKING = "Checking how notifications reach this phone…"
export const ALL_GOOD = "Notifications work on this phone."
export const NEEDS_ATTENTION = "Some steps need attention. Fix them, then run the check again."
const FIXES: Record<Fix, string> = {
  "open-settings": "Open notification settings",
  "open-category": "Open Sessions settings",
  "choose-service": "Choose a push service",
  "open-service": "Open app info",
  register: "Register again",
}
const STATE_ICONS: Record<Exclude<StepState, "running">, { icon: LucideIcon; className: string }> = {
  waiting: { icon: icons.option.unpicked, className: "text-muted-foreground" },
  ok: { icon: icons.notice.success, className: "text-emerald-700 dark:text-emerald-400" },
  warn: { icon: icons.notice.warning, className: "text-amber-700 dark:text-amber-400" },
  fail: { icon: icons.notice.error, className: "text-destructive" },
  skipped: { icon: icons.notice.info, className: "text-muted-foreground" },
}

function waiting(): Record<StepName, StepResult> {
  return Object.fromEntries(STEPS.map((name) => [name, WAITING])) as Record<StepName, StepResult>
}

/**
 * Whether the test push carrying `probe` reaches server `instance`'s receiver within `ms`, even while the app was
 * paused or before the check began to listen. False once `signal` aborts.
 */
function arrival(manager: PushManager, instance: string, probe: string, ms: number, signal: AbortSignal): Promise<boolean> {
  const heard = (last: { instance: string; probe: string } | null) => last?.instance === instance && last.probe === probe
  const stored = () => push?.takeProbe(instance) === probe
  return new Promise((resolve) => {
    const finish = (arrived: boolean) => {
      clearTimeout(timer)
      unsubscribe()
      lifecycle.remove()
      signal.removeEventListener("abort", abort)
      resolve(arrived)
    }
    const abort = () => finish(false)
    const unsubscribe = manager.probes.subscribe((last) => { if (heard(last)) finish(true) })
    const lifecycle = AppState.addEventListener("change", (state) => { if (state === "active" && stored()) finish(true) })
    const timer = setTimeout(() => finish(stored()), ms)
    signal.addEventListener("abort", abort)
    if (signal.aborted) abort()
    else if (heard(manager.probes.getState()) || stored()) finish(true)
  })
}

function settled(registration: Registration): Promise<RegistrationState> {
  const { state } = registration
  if (state.getState().status !== "starting") return Promise.resolve(state.getState())
  return new Promise((resolve) => {
    const finish = () => {
      clearTimeout(timer)
      unsubscribe()
      resolve(state.getState())
    }
    const unsubscribe = state.subscribe(({ status }) => { if (status !== "starting") finish() })
    const timer = setTimeout(finish, REGISTRATION_WAIT_MS)
  })
}

function checkDeps(manager: PushManager, server: string, signal: AbortSignal): CheckDeps {
  const registration = manager.registration(server)
  return {
    notificationsAllowed: () => !!push?.notificationsAllowed(),
    categoryBlocked: () => !!push?.sessionsChannelBlocked(),
    channels: () => push?.channels() ?? [],
    background: (id) => push?.channelBackground(id) ?? null,
    registration: () => settled(registration),
    subscription: () => registration.subscription(),
    heldEndpoint: () => registration.heldEndpoint(),
    sendTest: async (probe) => { await registration.testDelivery(probe) },
    arrived: (probe, ms) => arrival(manager, server, probe, ms, signal),
    probe: randomUUID,
    keepsMissed: async () => await registration.missedCursor() !== null,
    catchUpInBackground: () => !!push?.catchUpInBackground(server),
    now: Date.now,
    signal,
  }
}

function StepRow({ name, result, children }: { name: StepName; result: StepResult; children?: ReactNode }) {
  const shown = result.state === "running" ? null : STATE_ICONS[result.state]
  return <View testID={`check-${name}-${result.state}`} className="flex-row gap-3 py-2">
    <View className="w-5 pt-0.5">
      {shown ? <Icon icon={shown.icon} size="sm" className={shown.className} /> : <ActivityIndicator size="small" />}
    </View>
    <View className="min-w-0 flex-1 gap-1">
      <Text className="text-sm font-medium text-foreground">{STEP_TITLES[name]}</Text>
      <Text testID={`check-${name}`} className="text-sm text-muted-foreground">{result.text}</Text>
      {children}
    </View>
  </View>
}

/** Each step that push needs on this phone, then a test notification that must arrive. */
export function NotificationCheck({ server }: { server: string }) {
  const manager = usePush()
  const channels = useStore(manager.device, (device) => device.channels)
  const [results, setResults] = useState(waiting)
  const [running, setRunning] = useState(true)
  const [choosing, setChoosing] = useState(false)
  const checking = useRef<AbortController | null>(null)
  const bottomInset = useBottomInset()

  const run = useCallback(async () => {
    checking.current?.abort()
    const controller = new AbortController()
    checking.current = controller
    const { signal } = controller
    setRunning(true)
    setChoosing(false)
    setResults(waiting())
    manager.readAgain()
    push?.takeProbe(server)
    try {
      const { enabled, status } = manager.registration(server).state.getState()
      if (enabled && status !== "on" && status !== "starting") await manager.start(server)
      await runCheck(checkDeps(manager, server, signal), (name, result) => setResults((current) => ({ ...current, [name]: result })))
    } finally {
      if (!signal.aborted) setRunning(false)
    }
  }, [manager, server])

  useEffect(() => {
    void run()
    return () => checking.current?.abort()
  }, [run])

  async function registerAgain() {
    await manager.start(server)
    await run()
  }

  function fix(kind: Fix) {
    if (kind === "open-settings") void Linking.openSettings()
    else if (kind === "open-category") push?.openSessionsChannelSettings()
    else if (kind === "choose-service") setChoosing(true)
    else if (kind === "open-service") {
      const channel = manager.device.getState().channel
      if (channel) push?.openAppInfo(channel.id)
    } else void registerAgain()
  }

  async function choose(id: string) {
    try {
      await manager.changeChannel(id)
    } catch (error) {
      setResults((current) => ({ ...current, service: { state: "fail", text: errorMessage(error), fix: "choose-service" } }))
      return
    }
    await run()
  }

  const finished = Object.values(results)
  const summary = running ? CHECKING : finished.some(({ state }) => state === "fail" || state === "warn") ? NEEDS_ATTENTION : ALL_GOOD
  return <ScrollView className="flex-1 bg-background" contentContainerClassName="gap-2 p-4" contentContainerStyle={bottomInset}>
    <Text testID="check-summary" accessibilityLiveRegion="polite" className="text-base text-foreground">{summary}</Text>
    {STEPS.map((name) => {
      const { fix: needed } = results[name]
      return <StepRow key={name} name={name} result={results[name]}>
        {needed && <View className="flex-row">
          <Button testID={`check-fix-${name}`} label={FIXES[needed]} onPress={() => fix(needed)} />
        </View>}
        {name === "service" && choosing && <ChannelList channels={channels} onChoose={(id) => void choose(id)} />}
      </StepRow>
    })}
    <View className="flex-row pt-2">
      <Button testID="check-run-again" icon={icons.refresh} label={RUN_AGAIN} busy={running} onPress={() => void run()} />
    </View>
  </ScrollView>
}
