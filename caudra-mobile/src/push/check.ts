import { errorMessage } from "@/lib/error-message"
import { DISTRIBUTOR_REQUIRED, type RegistrationState } from "~/push/registration"
import type { PushChannel, Subscription } from "../../modules/push"

/** How long the round trip waits for its test push to arrive. */
export const ARRIVAL_WAIT_MS = 60_000
const MS_PER_SECOND = 1000
const ARRIVAL_WAIT = `${ARRIVAL_WAIT_MS / MS_PER_SECOND} seconds`

export const STEPS = ["permission", "category", "service", "background", "registration", "server", "roundtrip"] as const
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
export const SERVER_TOO_OLD = "Update caudra serve to check the subscription it holds."
export const SERVER_HOLDS_NONE = "The server holds no subscription for this phone."
export const SERVER_HOLDS_OTHER = "The server holds an older subscription for this phone."
export const SERVER_HOLDS_THIS = "The server holds this phone's subscription."
export const GOOGLE_LOST = `The push service accepted the test, but it did not arrive within ${ARRIVAL_WAIT}. Check that the phone is online and Google Play services is up to date.`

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
  now(): number
}

type Step = (deps: CheckDeps, channel: PushChannel | null) => StepResult | Promise<StepResult>

function serviceStep(deps: CheckDeps): { result: StepResult; channel: PushChannel | null } {
  const channels = deps.channels()
  const channel = channels.find((item) => item.saved) ?? null
  if (channel) return { result: { state: "ok", text: delivering(channel.name) }, channel }
  if (channels.length === 0) return { result: { state: "fail", text: DISTRIBUTOR_REQUIRED }, channel }
  return { result: { state: "fail", text: NO_SERVICE, fix: "choose-service" }, channel }
}

const CHECKS: Record<Exclude<StepName, "service">, Step> = {
  permission: (deps) => deps.notificationsAllowed()
    ? { state: "ok", text: PERMISSION_OK }
    : { state: "fail", text: PERMISSION_OFF, fix: "open-settings" },
  category: (deps) => deps.categoryBlocked()
    ? { state: "fail", text: CATEGORY_OFF, fix: "open-category" }
    : { state: "ok", text: CATEGORY_OK },
  background: (deps, channel) => {
    if (!channel || channel.kind === "google") return { state: "skipped", text: GOOGLE_BACKGROUND }
    const allowed = deps.background(channel.id)
    if (allowed === false) return { state: "warn", text: backgroundLimited(channel.name), fix: "open-service" }
    return { state: "ok", text: backgroundAllowed(channel.name) }
  },
  registration: async (deps) => {
    const state = await deps.registration()
    if (state.status === "on" && deps.subscription()) return { state: "ok", text: REGISTERED }
    return { state: "fail", text: state.detail ?? NOT_REGISTERED, fix: "register" }
  },
  server: async (deps) => {
    const held = await deps.heldEndpoint()
    if (held === undefined) return { state: "skipped", text: SERVER_TOO_OLD }
    if (held === null) return { state: "fail", text: SERVER_HOLDS_NONE, fix: "register" }
    if (held !== deps.subscription()?.endpoint) return { state: "fail", text: SERVER_HOLDS_OTHER, fix: "register" }
    return { state: "ok", text: SERVER_HOLDS_THIS }
  },
  roundtrip: async (deps, channel) => {
    const probe = deps.probe()
    const started = deps.now()
    await deps.sendTest(probe)
    if (await deps.arrived(probe, ARRIVAL_WAIT_MS)) return { state: "ok", text: receivedAfter(deps.now() - started) }
    if (channel?.kind === "unifiedpush") return { state: "fail", text: distributorLost(channel.name), fix: "open-service" }
    return { state: "fail", text: GOOGLE_LOST }
  },
}

/**
 * Runs every step in order, reporting each as it starts and ends. A failed step leaves the rest skipped, as each
 * step needs the ones before it; a warning does not.
 */
export async function runCheck(deps: CheckDeps, report: (name: StepName, result: StepResult) => void): Promise<void> {
  let channel: PushChannel | null = null
  let failed = false
  for (const name of STEPS) {
    if (failed) {
      report(name, AFTER_FAILURE)
      continue
    }
    report(name, RUNNING)
    let result: StepResult
    try {
      if (name === "service") ({ result, channel } = serviceStep(deps))
      else result = await CHECKS[name](deps, channel)
    } catch (error) {
      result = { state: "fail", text: errorMessage(error) }
    }
    report(name, result)
    failed = result.state === "fail"
  }
}
