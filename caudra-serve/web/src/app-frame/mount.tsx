import { useEffect, type ReactNode } from "react"
import { createRoot } from "react-dom/client"

import { call, failed, mounted, parentMessage, ready, type ParentMessage, type Theme } from "#web/apps/protocol"
import { dialogBlocked, violation } from "./blocked"
import { isComponent } from "./component"
import { Alert, ErrorBoundary, ToolError, type Caudra, type Change } from "./kit"
import "./styles.css"

/** How long the frame waits for the page's theme before it renders in the browser's own. */
const THEME_WAIT_MS = 1000
const NO_COMPONENT = "ui/index.tsx must export a React component as its default export."
const LOAD_FAILED = "The app's UI failed to load"
const RENDER_FAILED = "The app's UI failed"

type Pending = { resolve: (value: unknown) => void; reject: (error: ToolError) => void }

/** This document's own line to the page: the page hears the frame nowhere else. */
const channel = new MessageChannel()
const port = channel.port1
const pending = new Map<number, Pending>()
const listeners = new Set<(change: Change) => void>()
let lastId = 0
let shown: Theme = matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light"
let themed: (() => void) | null = null

function describe(error: unknown): string {
  return error instanceof Error ? `${error.name}: ${error.message}` : String(error)
}

function report(error: unknown) {
  port.postMessage(failed(describe(error)))
}

/** Tells the page once the app's tree committed, error fallback included. */
function Mounted({ children }: { children: ReactNode }) {
  useEffect(() => port.postMessage(mounted()), [])
  return children
}

function applyTheme(theme: Theme) {
  shown = theme
  document.documentElement.classList.toggle("dark", theme === "dark")
}

function hear(message: ParentMessage) {
  switch (message.kind) {
    case "reply": {
      const waiting = pending.get(message.id)
      if (!waiting) return
      pending.delete(message.id)
      if (message.ok) waiting.resolve(message.value)
      else waiting.reject(new ToolError(message.error.kind, message.error.message))
      return
    }
    case "theme":
      applyTheme(message.theme)
      themed?.()
      for (const listener of listeners) listener("theme")
      return
    case "changed":
      for (const listener of listeners) listener("state")
  }
}

const caudra: Caudra = {
  call<T>(tool: string, input: unknown = {}) {
    const id = ++lastId
    return new Promise<T>((resolve, reject) => {
      pending.set(id, { resolve: resolve as (value: unknown) => void, reject })
      port.postMessage(call(id, tool, input))
    })
  },
  get theme() {
    return shown
  },
  subscribe(listener) {
    listeners.add(listener)
    return () => void listeners.delete(listener)
  },
}

window.addEventListener("error", (event) => report(event.error ?? event.message))
window.addEventListener("unhandledrejection", (event) => report(event.reason))
document.addEventListener("securitypolicyviolation", (event) => report(violation(event)))
window.alert = () => report(dialogBlocked("alert"))
window.confirm = () => {
  report(dialogBlocked("confirm"))
  return false
}
window.prompt = () => {
  report(dialogBlocked("prompt"))
  return null
}
port.onmessage = (event) => {
  const message = parentMessage(event.data)
  if (message) hear(message)
}
Object.defineProperty(window, "caudra", { value: caudra })
applyTheme(shown)

await new Promise<void>((resolve) => {
  themed = resolve
  setTimeout(resolve, THEME_WAIT_MS)
  parent.postMessage(ready(), "*", [channel.port2])
})
themed = null

const root = document.body.appendChild(document.createElement("main"))
root.className = "min-h-dvh p-4"
const App = await import("@caudra/app-entry").then(
  (entry) => entry.default,
  (error: unknown) => {
    report(`${LOAD_FAILED}: ${describe(error)}`)
    return null
  }
)
if (App === null || !isComponent(App)) {
  if (App !== null) report(NO_COMPONENT)
  port.postMessage(mounted())
} else {
  createRoot(root).render(
    <Mounted>
      <ErrorBoundary
        onError={report}
        fallback={(error) => <Alert variant="destructive" title={RENDER_FAILED}>{error.message}</Alert>}
      >
        <App />
      </ErrorBoundary>
    </Mounted>
  )
}
