import { errorMessage } from "@/lib/error-message"
import { DISTRIBUTOR_REQUIRED, type RegistrationState } from "~/push/registration"
import type { PushChannel, Subscription } from "../../modules/push"

/** How long the round trip waits for its test push to arrive. */
export const ARRIVAL_WAIT_MS = 60_000
const MS_PER_SECOND = 1000
const ARRIVAL_WAIT = `${ARRIVAL_WAIT_MS / MS_PER_SECOND} seconds`

export const STEPS = ["permission", "category", "service", "background", "registration", "server", "roundtrip", "missed"] as const
export type StepName = (typeof STEPS)[number]
export type StepState = "waiting" | "running" | "ok" | "warn" | "fail" | "skipped"
/** What the screen offers to put a failed or warned step right. */
export type Fix = "open-settings" | "open-category" | "choose-service" | "open-service" | "register"

export interface StepResult {
  state: StepState
  text: string
  fix?: Fix
}

export const STEP_TITLES: Record<StepName, string> = {
  permission: "Notification permission",
  category: "Session alerts",
  service: "Push service",
  background: "Background delivery",
  registration: "Phone registration",
  server: "Server subscription",
  roundtrip: "Test notification",
  missed: "Missed alerts",
}

export const WAITING: StepResult = { state: "waiting", text: "Waiting" }
export const RUNNING: StepResult = { state: "running", text: "Checking…" }
export const AFTER_FAILURE: StepResult = { state: "skipped", text: "Fix the step above first." }
export const PERMISSION_OK = "Caudra may post notifications."
export const PERMISSION_OFF = "Notifications are off for Caudra."
export const CATEGORY_OK = "Session alerts are on."
export const CATEGORY_OFF = "The Sessions notification category is off."
export const NO_SERVICE = "No push service is selected."
export const GOOGLE_BACKGROUND = "Google Play services delivers in the background."
export const NOT_REGISTERED = "This phone is not registered with the push service."
export const REGISTERED = "This phone is registered with the push service."
export const STILL_REGISTERING = "This phone is still registering with the push service. Run the check again in a minute."
export const GOOGLE_STILL_REGISTERING = "Google Play services has not answered yet. Allow it to run in the background, then run the check again in a minute."
export const SERVER_TOO_OLD = "Update caudra serve to check the subscription it holds."
export const TEST_UNCONFIRMED = "The server sent a test notification. Update caudra serve to confirm that it arrives."
export const SERVER_HOLDS_NONE = "The server holds no subscription for this phone."
export const SERVER_HOLDS_OTHER = "The server holds an older subscription for this phone."
export const SERVER_HOLDS_THIS = "The server holds this phone's subscription."
export const GOOGLE_LOST = `The push service accepted the test, but it did not arrive within ${ARRIVAL_WAIT}. Check that the phone is online and Google Play services is up to date.`
export const MISSED_IN_BACKGROUND = "This phone fetches the alerts it missed while offline."
export const MISSED_IN_APP = "This phone fetches missed alerts only when you open Caudra. It fetches them in the background only from a server it reaches over HTTPS."
export const MISSED_TOO_OLD = "Update caudra serve to fetch the alerts this phone missed while offline."

export function delivering(name: string): string {
  return `Delivering through ${name}.`
}

export function backgroundAllowed(name: string): string {
  return `${name} may run in the background.`
}

export function backgroundLimited(name: string): string {
  return `Android may stop ${name} in the background, which delays notifications. Set its battery use to unrestricted.`
}

export function distributorLost(name: string): string {
  return `The push service accepted the test, but it did not arrive within ${ARRIVAL_WAIT}. Open ${name}, check that it is connected, and set its battery use to unrestricted.`
}

export function receivedAfter(ms: number): string {
  return `Received after ${Math.max(1, Math.round(ms / MS_PER_SECOND))} s.`
}

export interface CheckDeps {
  notificationsAllowed(): boolean
  categoryBlocked(): boolean
  /** The channels the phone offers, the saved one marked. */
  channels(): PushChannel[]
  /** Whether distributor `id` runs unrestricted in the background; null when Android does not say. */
  background(id: string): boolean | null
  /** The registration's state once it is not starting, so a check opened mid-registration waits for its outcome. */
  registration(): RegistrationState | Promise<RegistrationState>
  subscription(): Subscription | null
  /** The endpoint the server holds: null for none, undefined from a server too old to say. */
  heldEndpoint(): Promise<string | null | undefined>
  /** Sends a test push carrying `probe`; throws why the server or push service refused it. */
  sendTest(probe: string): Promise<void>
  /** Whether the test push carrying `probe` arrived within `ms`. */
  arrived(probe: string, ms: number): Promise<boolean>
  probe(): string
  /** Whether the server keeps the alerts this phone missed, which older servers do not. */
  keepsMissed(): Promise<boolean>
  /** Whether the phone fetches them while the app is closed, which needs an answer binding. */
  catchUpInBackground(): boolean
  now(): number
  /** Stops the check: no step starts or reports after it aborts. */
  signal: AbortSignal
}

/** What earlier steps learned that later ones need. */
interface Found {
  channel: PushChannel | null
  /** Whether the server echoes the probe, which older servers drop. */
  echoesProbe: boolean
}

type Step = (deps: CheckDeps, found: Found) => StepResult | Promise<StepResult>

const CHECKS: Record<StepName, Step> = {
  permission: (deps) => deps.notificationsAllowed()
    ? { state: "ok", text: PERMISSION_OK }
    : { state: "fail", text: PERMISSION_OFF, fix: "open-settings" },
  category: (deps) => deps.categoryBlocked()
    ? { state: "fail", text: CATEGORY_OFF, fix: "open-category" }
    : { state: "ok", text: CATEGORY_OK },
  service: (deps, found) => {
    const channels = deps.channels()
    found.channel = channels.find((item) => item.saved) ?? null
    if (found.channel) return { state: "ok", text: delivering(found.channel.name) }
    if (channels.length === 0) return { state: "fail", text: DISTRIBUTOR_REQUIRED }
    return { state: "fail", text: NO_SERVICE, fix: "choose-service" }
  },
  background: (deps, { channel }) => {
    if (!channel || channel.kind === "google") return { state: "skipped", text: GOOGLE_BACKGROUND }
    const allowed = deps.background(channel.id)
    if (allowed === false) return { state: "warn", text: backgroundLimited(channel.name), fix: "open-service" }
    return { state: "ok", text: backgroundAllowed(channel.name) }
  },
  registration: async (deps, { channel }) => {
    const state = await deps.registration()
    if (state.status === "on" && deps.subscription()) return { state: "ok", text: REGISTERED }
    if (state.status === "starting") return { state: "fail", text: channel?.kind === "google" ? GOOGLE_STILL_REGISTERING : STILL_REGISTERING }
    return { state: "fail", text: state.detail ?? NOT_REGISTERED, fix: "register" }
  },
  server: async (deps, found) => {
    const held = await deps.heldEndpoint()
    if (held === undefined) {
      found.echoesProbe = false
      return { state: "skipped", text: SERVER_TOO_OLD }
    }
    if (held === null) return { state: "fail", text: SERVER_HOLDS_NONE, fix: "register" }
    if (held !== deps.subscription()?.endpoint) return { state: "fail", text: SERVER_HOLDS_OTHER, fix: "register" }
    return { state: "ok", text: SERVER_HOLDS_THIS }
  },
  roundtrip: async (deps, { channel, echoesProbe }) => {
    const probe = deps.probe()
    const started = deps.now()
    await deps.sendTest(probe)
    if (!echoesProbe) return { state: "skipped", text: TEST_UNCONFIRMED }
    if (await deps.arrived(probe, ARRIVAL_WAIT_MS)) return { state: "ok", text: receivedAfter(deps.now() - started) }
    if (channel?.kind === "unifiedpush") return { state: "fail", text: distributorLost(channel.name), fix: "open-service" }
    return { state: "fail", text: GOOGLE_LOST }
  },
  missed: async (deps) => {
    const keeps = await deps.keepsMissed().catch((error: unknown) => errorMessage(error))
    if (typeof keeps === "string") return { state: "warn", text: keeps }
    if (!keeps) return { state: "skipped", text: MISSED_TOO_OLD }
    if (deps.catchUpInBackground()) return { state: "ok", text: MISSED_IN_BACKGROUND }
    return { state: "warn", text: MISSED_IN_APP }
  },
}

/**
 * Runs every step in order, reporting each as it starts and ends. A failed step leaves the rest skipped, as each
 * step needs the ones before it; a warning does not.
 */
export async function runCheck(deps: CheckDeps, report: (name: StepName, result: StepResult) => void): Promise<void> {
  const found: Found = { channel: null, echoesProbe: true }
  let failed = false
  for (const name of STEPS) {
    if (failed) {
      report(name, AFTER_FAILURE)
      continue
    }
    report(name, RUNNING)
    let result: StepResult
    try {
      result = await CHECKS[name](deps, found)
    } catch (error) {
      result = { state: "fail", text: errorMessage(error) }
    }
    if (deps.signal.aborted) return
    report(name, result)
    failed = result.state === "fail"
  }
}
