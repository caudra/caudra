import { z } from "zod"

import type { ApplePushModule, Subscription } from "../../modules/push"

/** The relay that turns an APNs device token into a Web Push endpoint, bound to one server's VAPID key. */
export const PUSH_RELAY_ORIGIN = "https://push.caudra.ai"
export const APNS_REGISTER_PATH = "/v1/apns/register"
const HTTPS = "https://"
const DEFAULT_ENVIRONMENT = "production"
const RELAY_TIMEOUT_MS = 15_000
const TOKEN_TIMEOUT_MS = 15_000
export const NO_TOKEN = "iOS did not give Caudra a push token. Try again later."
export const RELAY_FAILED = "The push relay could not register this phone. Try again later."

const environmentSchema = z.enum(["development", "production"])
const relayAnswerSchema = z.object({ endpoint: z.string().startsWith(HTTPS) })

export type ApnsEnvironment = z.output<typeof environmentSchema>

export interface RelayRegistration {
  /** The APNs device token, lowercase hex. */
  token: string
  /** The app's bundle id. */
  topic: string
  environment: ApnsEnvironment
  /** The server's VAPID public key, base64url, which the endpoint only accepts pushes signed with. */
  vapid: string
}

/** The APNs gateway the app's `aps-environment` entitlement names, which app.config.ts passes in `extra`. */
export function apnsEnvironment(value: unknown): ApnsEnvironment {
  return environmentSchema.catch(DEFAULT_ENVIRONMENT).parse(value)
}

export function relayRequest(registration: RelayRegistration): [string, RequestInit] {
  return [`${PUSH_RELAY_ORIGIN}${APNS_REGISTER_PATH}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(registration),
  }]
}

/** The endpoint the relay answered with, or a failure the settings screen can show. */
export function relayEndpoint(data: unknown): string {
  const answer = relayAnswerSchema.safeParse(data)
  if (!answer.success) throw new Error(RELAY_FAILED)
  return answer.data.endpoint
}

export async function registerWithRelay(send: typeof fetch, registration: RelayRegistration): Promise<string> {
  const [url, init] = relayRequest(registration)
  const response = await send(url, { ...init, signal: AbortSignal.timeout(RELAY_TIMEOUT_MS) })
  if (!response.ok) throw new Error(RELAY_FAILED)
  return relayEndpoint(await response.json().catch(() => null))
}

function withTimeout<T>(promise: Promise<T>, ms: number, message: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const expired = new Promise<never>((_, reject) => { timer = setTimeout(() => reject(new Error(message)), ms) })
  return Promise.race([promise, expired]).finally(() => clearTimeout(timer))
}

type ApnsNative = Pick<ApplePushModule, "topic" | "deviceToken" | "subscriptionKeys" | "forgetInstance">

/** How server `instance` gets its subscription on iOS: the APNs token through the relay, with this install's keys. */
export function apnsSubscriber(native: ApnsNative, instance: string, environment: ApnsEnvironment, send: typeof fetch) {
  let current: Subscription | null = null
  return {
    async register(vapid: string) {
      current = null
      const [token, keys] = await Promise.all([withTimeout(native.deviceToken(), TOKEN_TIMEOUT_MS, NO_TOKEN), native.subscriptionKeys(instance)])
      const endpoint = await registerWithRelay(send, { token, topic: native.topic, environment, vapid })
      current = { endpoint, ...keys }
    },
    unregister() {
      current = null
      native.forgetInstance(instance)
    },
    subscription: () => current,
    kind: () => "apns" as const,
  }
}
