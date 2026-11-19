/// <reference lib="webworker" />
import { alertTarget, pushTarget } from "@/push/route"
import { OPEN_INBOX_MESSAGE, OPEN_INBOX_PAGE } from "#web/push/open-inbox"

declare const self: ServiceWorkerGlobalScope

// Session ids cannot contain a slash, so this never replaces a session alert.
const QUIET_TAG = "/quiet"

self.addEventListener("install", (event) => event.waitUntil(self.skipWaiting()))
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()))

const windows = () => self.clients.matchAll({ type: "window", includeUncontrolled: true })

async function acknowledgeQuietly() {
  // userVisibleOnly requires a notification even when we suppress the alert.
  await self.registration.showNotification("Caudra", { tag: QUIET_TAG, silent: true })
  for (const notification of await self.registration.getNotifications({ tag: QUIET_TAG })) notification.close()
}

self.addEventListener("push", (event) => {
  event.waitUntil((async () => {
    let alert
    try { alert = event.data?.json() } catch { return acknowledgeQuietly() }
    if (!alertTarget(alert) || (await windows()).some((tab) => tab.focused)) return acknowledgeQuietly()
    await self.registration.showNotification(alert.title, { body: alert.body, tag: alert.id, data: alert.url })
  })())
})

async function openInbox() {
  const tab = (await windows())[0]
  if (!tab) return void await self.clients.openWindow(OPEN_INBOX_PAGE)
  await tab.focus()
  tab.postMessage(OPEN_INBOX_MESSAGE)
}

async function openSession(session: string) {
  const path = `/sessions/${encodeURIComponent(session)}`
  const tab = (await windows()).find((client) => new URL(client.url).pathname === path)
  if (tab) await tab.focus()
  else await self.clients.openWindow(path)
}

self.addEventListener("notificationclick", (event) => {
  event.notification.close()
  const data = event.notification.data
  const target = typeof data === "string" ? pushTarget(data) : null
  if (target?.kind === "inbox") event.waitUntil(openInbox())
  else if (target) event.waitUntil(openSession(target.route.session))
})
