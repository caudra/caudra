import { signedIn } from "@/lib/api"

const WORKER = "/sw.js"
const SELF_PUSH = "/api/devices/self/push"
const CLEANUP_TIMEOUT_MS = 5000
const send = (path: string, init?: RequestInit) => signedIn(fetch, localStorage)(path, init)

export function unsupported(): string | null {
  if (!window.isSecureContext) return "Notifications need HTTPS or localhost"
  if (!("serviceWorker" in navigator && "PushManager" in window && "Notification" in window)) return "This browser does not support notifications"
  return null
}

export async function subscription() {
  const worker = await navigator.serviceWorker?.getRegistration("/")
  return (await worker?.pushManager?.getSubscription()) ?? null
}

export async function serverKey(): Promise<string> {
  const response = await send("/api/push/vapid")
  return (await response.json()).public_key
}

export async function enableNotifications(key: string) {
  if (await Notification.requestPermission() !== "granted") throw new Error("Allow notifications in your browser settings to receive session alerts.")
  await navigator.serviceWorker.register(WORKER, { scope: "/", type: import.meta.env.DEV ? "module" : "classic", updateViaCache: "none" })
  const worker = await navigator.serviceWorker.ready
  const sub = await worker.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key })
  try {
    const { endpoint, keys } = sub.toJSON()
    await send(SELF_PUSH, {
      method: "PUT", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ endpoint, ...keys, kind: "unifiedpush", browser: true }),
    })
  } catch (error) {
    await sub.unsubscribe()
    throw error
  }
}

export async function disableNotifications() {
  try {
    await send(SELF_PUSH, { method: "DELETE", signal: AbortSignal.timeout(CLEANUP_TIMEOUT_MS) })
  } finally {
    await (await subscription())?.unsubscribe()
  }
}

export async function beforeSignOut() {
  if (await subscription()) await disableNotifications()
}
