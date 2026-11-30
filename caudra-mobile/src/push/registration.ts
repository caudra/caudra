import { z } from "zod"
import { createStore } from "zustand/vanilla"

import { errorMessage } from "@/lib/error-message"
import { Refused } from "@/lib/api"
import { NoAnswer, OtherServer } from "@/connection/diagnosis"

import type { Subscription } from "../../modules/push"

export const PUSH_PATH = "/api/devices/self/push"
export const TEST_PUSH_PATH = `${PUSH_PATH}/test`
export const MISSED_PATH = `${PUSH_PATH}/missed`
/** Without `after`, the server answers only the newest seq it sent this phone. */
const missedSchema = z.object({ cursor: z.number() })
const deliverySchema = z.object({ last_accepted: z.iso.datetime({ offset: true }).nullable() })
/** An older server leaves `endpoint` out. */
const heldSchema = z.object({ endpoint: z.string().nullable().optional() })
const receiptSchema = deliverySchema.extend({ status: z.enum(["accepted", "gone", "retry", "rejected", "too_large", "failed"]) })
const DELIVERY_ERRORS = {
  gone: "The subscription expired. Turn notifications off and on again.",
  retry: "The push service is busy or unreachable. Try again later.",
  rejected: "The push service refused the notification. Try registering again.",
  too_large: "The push service refused the notification size.",
  failed: "The server could not send the test notification. Check the server log.",
}
export const VAPID_PATH = "/api/push/vapid"
export const PREFERENCE_KEY = "caudra.push.enabled"
export const STATUS_KEY = "caudra.push.status"
export const DELETE_KEY = "caudra.push.delete"
const REQUEST_TIMEOUT_MS = 15_000
const CONFLICT = 409
const NOT_FOUND = 404
const METHOD_NOT_ALLOWED = 405
const TEST_UPGRADE = "Update caudra serve to send test notifications from this server."
const ACTION_REQUIRED = "ACTION_REQUIRED"
const INVALID_KEY = "The server returned no push key."
export const REGISTRATION_FAILED = "The push service could not register this phone. Try again or change the push service."
/** How a request that timed out or was cancelled fails. */
const TRANSPORT_ABORTS: ReadonlySet<string> = new Set(["TimeoutError", "AbortError"])
export const DISTRIBUTOR_REQUIRED = "Install a push service app such as ntfy, then try again. Allow it to run in the background and exempt it from battery optimization."
/** How long the push service gets to answer a registration before it is asked again, doubling each time. */
export const ANSWER_WAIT_MS = 10_000
export const REGISTRATION_RETRIES = 3
export const NO_ANSWER = "The push service did not answer. Check the phone's connection and try again, or change the push service."
export const GOOGLE_UNAVAILABLE = "Google Play services is missing or turned off. Turn it on, or choose another push service."
export const GOOGLE_NO_ANSWER = "Google Play services did not answer. Allow it to run in the background, then try again."
const GOOGLE_PREFIX = "GOOGLE:"

/** What a Play services error code, such as `PHONE_REGISTRATION_ERROR`, tells the user. */
export function googleRefused(code: string): string {
  return `Google Play services refused to register this phone (${code}).`
}

export type PushStatus = "off" | "starting" | "on" | "server-off" | "unavailable" | "permission" | "error"
/** What kind of thing failed, from a fixed list, so a report can name it without quoting the message. */
export type PushFailureKind = "server-refused" | "connection" | "no-push-key" | "push-service" | "push-service-silent" | "no-distributor" | "unexpected"
export interface PushFailure {
  kind: PushFailureKind
  /** The server's HTTP status, when it refused. */
  httpStatus: number | null
}
export interface RegistrationState {
  enabled: boolean | null
  status: PushStatus
  /** The message the settings screen shows, which may quote the server or the push service. */
  detail: string | null
  failure: PushFailure | null
}
interface Storage {
  getItem(key: string): string | null
  setItem(key: string, value: string): void
  removeItem(key: string): void
}
export interface RegistrationDeps {
  storage: Storage
  request(path: string, init?: RequestInit): Promise<Response>
  /** Asks for a subscription for this server's key: Android delivers it as an event later, iOS by the time this settles. */
  register(vapid: string): void | Promise<void>
  unregister(): void
  subscription(): Subscription | null
  kind(): "fcm" | "unifiedpush" | "apns"
  /** The live payload schema this phone renders as a card, when it renders one. */
  live?: number
  /** The phone's record of the server's alerts, on a phone that catches up on missed alerts. */
  alerts?: AlertRecord
}

/** Where a catch-up starts. Forgetting the server raises its `generation`, so an answer that arrives after it changes nothing. */
export interface AlertRecord {
  read(): { generation: number; seeded: boolean }
  /** Starts the record at `cursor` unless it holds one already. */
  seed(generation: number, cursor: number): boolean
  /** Marks the alerts up to `cursor` handled without posting them, only while the app shows this server. */
  seen(generation: number, cursor: number): boolean
}

/** What a server that refuses push answers with its 409. */
const conflictSchema = z.object({ reason: z.enum(["disabled", "unavailable"]) })

/** Whether the server's 409, whose body the refusal's message holds, says push is off there. */
function pushDisabled(error: Error): boolean {
  try {
    return conflictSchema.safeParse(JSON.parse(error.message)).data?.reason === "disabled"
  } catch {
    return false
  }
}

/** A failure whose kind the registration knows where it happens. */
class KnownFailure extends Error {
  readonly kind: PushFailureKind

  constructor(kind: PushFailureKind, message: string) {
    super(message)
    this.kind = kind
  }
}

function known(kind: PushFailureKind): PushFailure {
  return { kind, httpStatus: null }
}

function failureKind(error: unknown): PushFailureKind {
  if (error instanceof KnownFailure) return error.kind
  if (error instanceof NoAnswer || error instanceof OtherServer || error instanceof TypeError) return "connection"
  const name = typeof error === "object" && error !== null && "name" in error ? error.name : null
  return typeof name === "string" && TRANSPORT_ABORTS.has(name) ? "connection" : "unexpected"
}

export function pushFailure(error: unknown): Pick<RegistrationState, "status" | "detail" | "failure"> {
  const httpStatus = error instanceof Error && "status" in error && typeof error.status === "number" ? error.status : null
  if (error instanceof Error && httpStatus === CONFLICT) {
    return { status: pushDisabled(error) ? "server-off" : "unavailable", detail: null, failure: null }
  }
  return { status: "error", detail: errorMessage(error), failure: httpStatus === null ? known(failureKind(error)) : { kind: "server-refused", httpStatus } }
}

/** What a push service's registration failure tells the user, worded for Google Play services when it is the channel. */
function failureText(reason: string, google: boolean): string {
  if (reason.startsWith(GOOGLE_PREFIX)) return googleRefused(reason.slice(GOOGLE_PREFIX.length))
  if (reason === ACTION_REQUIRED) return google ? GOOGLE_UNAVAILABLE : DISTRIBUTOR_REQUIRED
  return REGISTRATION_FAILED
}

export function createRegistration(deps: RegistrationDeps) {
  const preference = deps.storage.getItem(PREFERENCE_KEY)
  const remembered = deps.storage.getItem(STATUS_KEY)
  const state = createStore<RegistrationState>(() => ({
    enabled: preference === null ? null : preference === "true",
    status: remembered === "server-off" || remembered === "unavailable" ? remembered : "off",
    detail: null,
    failure: null,
  }))
  let epoch = 0
  let forgotten = false
  let work = Promise.resolve()
  let answer: ReturnType<typeof setTimeout> | undefined

  function status(value: PushStatus, detail: string | null = null, failure: PushFailure | null = null) {
    if (forgotten) return
    state.setState({ status: value, detail, failure })
    deps.storage.setItem(STATUS_KEY, value)
  }

  function enqueue(run: () => Promise<void>) {
    const generation = epoch
    const pending = work.then(run).catch((error: unknown) => {
      if (!forgotten && generation === epoch) {
        const failure = pushFailure(error)
        status(failure.status, failure.detail, failure.failure)
      }
    })
    work = pending
    return pending
  }

  function request(path: string, init?: RequestInit) {
    return deps.request(path, { ...init, signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS) })
  }

  async function removeSubscription() {
    deps.storage.setItem(DELETE_KEY, "true")
    await request(PUSH_PATH, { method: "DELETE" })
    deps.storage.removeItem(DELETE_KEY)
  }

  async function upload(subscription: Subscription, generation: number) {
    if (forgotten || generation !== epoch || !state.getState().enabled) return
    await request(PUSH_PATH, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ endpoint: subscription.endpoint, p256dh: subscription.p256dh, auth: subscription.auth, kind: deps.kind(), live: deps.live }),
    })
    if (generation === epoch) status("on")
    if (deps.alerts?.read().seeded === false) void record("seed", generation).catch((error: unknown) => console.warn("Caudra could not read the server's missed alerts", error))
  }

  /** The newest alert the server sent this phone: null from a server too old to keep missed alerts. */
  async function missedCursor(): Promise<number | null> {
    try {
      const response = await request(MISSED_PATH)
      return missedSchema.parse(await response.json()).cursor
    } catch (error) {
      if (error instanceof Refused && (error.status === NOT_FOUND || error.status === METHOD_NOT_ALLOWED)) return null
      throw error
    }
  }

  /** Hands the server's cursor to the phone's record, unless this registration or the record changed while it was read. */
  async function record(mark: "seed" | "seen", generation: number) {
    const alerts = deps.alerts
    if (!alerts) return
    const ledger = alerts.read().generation
    const cursor = await missedCursor()
    if (cursor !== null && !forgotten && generation === epoch) alerts[mark](ledger, cursor)
  }

  /** Asks again when the push service neither answers nor fails, as the embedded FCM distributor does when Google Play services is unavailable. */
  function awaitAnswer(generation: number, attempt: number) {
    clearTimeout(answer)
    answer = setTimeout(() => {
      if (forgotten || generation !== epoch) return
      if (attempt < REGISTRATION_RETRIES) {
        void start(attempt + 1)
        return
      }
      ++epoch
      status("error", deps.kind() === "fcm" ? GOOGLE_NO_ANSWER : NO_ANSWER, known("push-service-silent"))
    }, ANSWER_WAIT_MS * 2 ** attempt)
  }

  function start(attempt = 0) {
    const generation = ++epoch
    return enqueue(async () => {
      if (forgotten || generation !== epoch) return
      if (deps.storage.getItem(DELETE_KEY)) await removeSubscription()
      if (!state.getState().enabled) return
      status("starting")
      const response = await request(VAPID_PATH)
      const data: unknown = await response.json()
      if (typeof data !== "object" || data === null || !("public_key" in data) || typeof data.public_key !== "string" || !data.public_key) throw new KnownFailure("no-push-key", INVALID_KEY)
      if (forgotten || generation !== epoch) return
      try {
        await deps.register(data.public_key)
      } catch (error) {
        throw new KnownFailure("push-service", errorMessage(error))
      }
      if (forgotten || generation !== epoch) return
      const subscription = deps.subscription()
      if (subscription) await upload(subscription, generation)
      else awaitAnswer(generation, attempt)
    })
  }

  return {
    state,
    start: () => start(),
    async lastAccepted() {
      const response = await request(PUSH_PATH)
      return deliverySchema.parse(await response.json()).last_accepted
    },
    /** The endpoint the server holds for this phone: null for none, undefined from a server too old to say. */
    async heldEndpoint() {
      const response = await request(PUSH_PATH)
      return heldSchema.parse(await response.json()).endpoint
    },
    subscription: () => deps.subscription(),
    missedCursor,
    /** Marks every alert the server sent so far handled while the app shows this server, so a later catch-up posts none. */
    acknowledge: () => record("seen", epoch),
    /** Sends a test push, carrying `probe` when given so the phone can tell it arrived. */
    async testDelivery(probe?: string) {
      const init: RequestInit = probe === undefined
        ? { method: "POST" }
        : { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ probe }) }
      const response = await request(TEST_PUSH_PATH, init).catch((error: unknown) => {
        if (!(error instanceof Refused)) throw error
        if (error.status === NOT_FOUND || error.status === METHOD_NOT_ALLOWED) throw new Error(TEST_UPGRADE)
        if (error.status === CONFLICT) {
          let refusal: unknown
          try { refusal = JSON.parse(error.message) } catch { throw error }
          if (typeof refusal === "object" && refusal !== null && "message" in refusal && typeof refusal.message === "string") throw new Error(refusal.message)
        }
        throw error
      })
      const receipt = receiptSchema.parse(await response.json())
      if (receipt.status !== "accepted") throw new Error(DELIVERY_ERRORS[receipt.status])
      return receipt.last_accepted
    },
    setEnabled(enabled: boolean, permitted = true) {
      ++epoch
      state.setState({ enabled })
      deps.storage.setItem(PREFERENCE_KEY, String(enabled))
      if (enabled) {
        if (permitted) return start()
        status("permission")
        return Promise.resolve()
      }
      status("off")
      deps.unregister()
      return enqueue(removeSubscription)
    },
    permissionDenied() {
      status("permission")
    },
    registered(subscription: Subscription) {
      clearTimeout(answer)
      const generation = epoch
      return enqueue(() => upload(subscription, generation))
    },
    unregistered() {
      clearTimeout(answer)
      status("off")
      return enqueue(removeSubscription)
    },
    resetDistributor() {
      ++epoch
      status("off")
      deps.unregister()
      return enqueue(removeSubscription)
    },
    /** The phone offers no push channel: no distributor installed, and no Google push. */
    noChannel() {
      ++epoch
      status("error", DISTRIBUTOR_REQUIRED, known("no-distributor"))
    },
    failed(reason: string) {
      if (!state.getState().enabled) return
      ++epoch
      const required = reason === ACTION_REQUIRED
      status("error", failureText(reason, deps.kind() === "fcm"), known(required ? "no-distributor" : "push-service"))
    },
    forget() {
      forgotten = true
      ++epoch
      deps.unregister()
      return enqueue(removeSubscription)
    },
  }
}

export type Registration = ReturnType<typeof createRegistration>
