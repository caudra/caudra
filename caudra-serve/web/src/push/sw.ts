/// <reference lib="webworker" />
import { parsePushRoute } from "@/push/route"

declare const self: ServiceWorkerGlobalScope

self.addEventListener("install", (event) => event.waitUntil(self.skipWaiting()))
self.addEventListener("activate", (event) => event.waitUntil(self.clients.claim()))

const windows = () => self.clients.matchAll({ type: "window", includeUncontrolled: true })

self.addEventListener("push", (event) => {
  event.waitUntil((async () => {
    const alert = event.data?.json()
    if (typeof alert?.url !== "string" || typeof alert.title !== "string" || typeof alert.body !== "string") return
    const route = parsePushRoute(alert.url)
    if (!route || route.session !== alert.id || (await windows()).some((tab) => tab.focused)) return
    await self.registration.showNotification(alert.title, { body: alert.body, tag: alert.id, data: alert.url })
  })())
})

self.addEventListener("notificationclick", (event) => {
  event.notification.close()
  const data = event.notification.data
  const route = typeof data === "string" && parsePushRoute(data)
  if (!route) return
  const path = `/sessions/${encodeURIComponent(route.session)}`
  event.waitUntil((async () => {
    const tab = (await windows()).find((client) => new URL(client.url).pathname === path)
    if (tab) await tab.focus()
    else await self.clients.openWindow(path)
  })())
})
