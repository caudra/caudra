import "@/lib/zod-jitless"
import { setNonce } from "get-nonce"
import { StrictMode } from "react"
import { createRoot } from "react-dom/client"

import "./index.css"
import { RouterProvider } from "@tanstack/react-router"
import { openAcpSocket, socketUrl } from "@/acp/socket"
import { appRouter, routerSessionRoute, syncSessionRoute } from "@/router"
import { frameScheduler } from "@/lib/frame"
import { takeLoginCode } from "@/lib/login-link"
import { treatPenHoverAsMouse } from "@/lib/pen-hover"
import { randomId } from "@/lib/random-id"
import { toastNotifier } from "@/lib/toast"
import { images } from "@/media/image-store"
import { createAppStore, StoreContext } from "@/store"
import { migrateStoredIds } from "@/store/stored-ids"

if (import.meta.env.DEV) {
  void import("react-grab")
}

const styleNonce = document.querySelector<HTMLMetaElement>(
  'meta[property="csp-nonce"]'
)?.nonce
if (styleNonce) {
  setNonce(styleNonce)
}

treatPenHoverAsMouse(window)

function later(run: () => void, ms: number): () => void {
  const timer = setTimeout(run, ms)
  return () => clearTimeout(timer)
}

migrateStoredIds(localStorage)
const loginCode = takeLoginCode()
const router = appRouter()
const store = createAppStore({
  fetch: (path, init) => fetch(path, init),
  storage: localStorage,
  tabStorage: sessionStorage,
  openSocket: (ticket, node, instance) => openAcpSocket(socketUrl(location, node, instance), ticket),
  route: routerSessionRoute(router, localStorage),
  schedule: frameScheduler({ requestFrame: (run) => requestAnimationFrame(run), setTimeout: later }),
  newPromptId: randomId,
  setTimeout: later,
  notify: toastNotifier,
  dev: import.meta.env.DEV,
})
store.subscribe((state, previous) => {
  if (state.connection === "signed-out" && previous.connection !== "signed-out") images.clear()
})
const redeem = () => void store.getState().connect(takeLoginCode())
syncSessionRoute(router, store)
addEventListener("hashchange", redeem)
void store.getState().connect(loginCode)
store.getState().watch()

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <StoreContext.Provider value={store}>
      <RouterProvider router={router} />
    </StoreContext.Provider>
  </StrictMode>
)
