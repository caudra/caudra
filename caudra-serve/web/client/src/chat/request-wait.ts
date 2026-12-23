import type { StructuredNotification } from "@/acp/structured"

/** What a request without output waits for: its provider since `sentAt`, or `retryAt`, when it is
 * tried again after it failed. */
export type RequestWait =
  | { kind: "provider"; provider: string; model: string; accepted: boolean; sentAt: number; slowAfterMs: number }
  | { kind: "retry"; message: string; delayMs: number; retryAt: number }

/** What the request waits for once `notification` was heard at `at`: null once output came or the
 * request ended, and undefined where it says nothing of that. */
export function waitOf({ event }: StructuredNotification, at: number): RequestWait | null | undefined {
  if (!("type" in event)) return undefined
  if (event.type === "retry") return { kind: "retry", message: event.message, delayMs: event.delay_ms, retryAt: at + event.delay_ms }
  if (event.type !== "request_wait") return undefined
  if (event.wait === null) return null
  const { provider, model, accepted, elapsed_ms, slow_after_ms } = event.wait
  return { kind: "provider", provider, model, accepted, sentAt: at - elapsed_ms, slowAfterMs: slow_after_ms }
}
