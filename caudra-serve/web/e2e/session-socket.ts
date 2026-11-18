import type { Page } from "@playwright/test"

type TestWindow = Window & { sessionSocket?: WebSocket }

export function captureSessionSocket(page: Page) {
  return page.addInitScript(() => {
    const Native = window.WebSocket
    window.WebSocket = class extends Native {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols)
        if (String(url).endsWith("/api/acp?node=self")) (window as TestWindow).sessionSocket = this
      }
    }
  })
}

/** Releases the server's live session; the next load must restore it from storage. */
export function closeSession(page: Page, sessionId: string) {
  return page.evaluate(sessionId => new Promise<void>((resolve, reject) => {
    const socket = (window as TestWindow).sessionSocket!
    const id = `e2e-${crypto.randomUUID()}`
    const timer = setTimeout(() => {
      socket.removeEventListener("message", hear)
      reject(new Error("ACP fixture request timed out"))
    }, 15_000)
    const hear = (event: MessageEvent) => {
      const message = JSON.parse(event.data)
      if (message.id !== id) return
      clearTimeout(timer)
      socket.removeEventListener("message", hear)
      if (message.error) reject(new Error(JSON.stringify(message.error)))
      else resolve()
    }
    socket.addEventListener("message", hear)
    socket.send(JSON.stringify({ jsonrpc: "2.0", id, method: "session/close", params: { sessionId } }))
  }), sessionId)
}
