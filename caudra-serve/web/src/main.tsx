import "#web/lib/zod-jitless"
import { setNonce } from "get-nonce"
import { StrictMode } from "react"
import { createRoot } from "react-dom/client"

import "./index.css"
import { RouterProvider } from "@tanstack/react-router"
import { openAcpSocket, socketUrl } from "@/acp/socket"
import { appRouter, routerSessionRoute, syncSessionRoute, takePromptLink } from "#web/router"
import { frameScheduler } from "@/lib/frame"
import { LOG_CRASHES } from "#web/lib/crash-log"
import { takeLoginCode } from "#web/lib/login-link"
import { treatPenHoverAsMouse } from "#web/lib/pen-hover"
import { randomId } from "@/lib/random-id"
import { recoverStaleBuild } from "#web/lib/stale-build"
import { toastNotifier } from "#web/lib/toast"
import { BUILD_META, pageBuild } from "@/lib/version"
import { images } from "#web/media/image-store"
import { beforeSignOut, subscription } from "#web/push/browser"
import { createAppStore, StoreContext } from "@/store"
import { HTTP3_META, HTTP3_OFFERED, offerWebTransport } from "@/transport/socket"
import { migrateStoredIds } from "#web/store/stored-ids"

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

const bundleBuild = pageBuild(document.querySelector<HTMLMetaElement>(`meta[name="${BUILD_META}"]`)?.content)
recoverStaleBuild({
  target: window,
  fetch: (path, init) => fetch(path, init),
  storage: sessionStorage,
  now: Date.now,
  reload: () => location.reload(),
  pageBuild: bundleBuild,
})

if ("WebTransport" in window && document.querySelector<HTMLMetaElement>(`meta[name="${HTTP3_META}"]`)?.content === HTTP3_OFFERED) {
  offerWebTransport((url) => new WebTransport(url))
}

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
  openSocket: (ticket, target) => openAcpSocket(socketUrl(location, target), ticket),
  route: routerSessionRoute(router, localStorage),
  schedule: frameScheduler({ requestFrame: (run) => requestAnimationFrame(run), cancelFrame: (id) => cancelAnimationFrame(id), setTimeout: later }),
  newPromptId: randomId,
  setTimeout: later,
  notify: toastNotifier,
  beforeSignOut,
  dev: import.meta.env.DEV,
  bundleBuild,
  appTabs: true,
})
store.subscribe((state, previous) => {
  if (state.connection === "signed-out" && previous.connection !== "signed-out") {
    images.clear()
    void subscription().then((sub) => sub?.unsubscribe()).catch(() => undefined)
  }
})
const redeem = () => void store.getState().connect(takeLoginCode())
syncSessionRoute(router, store)
takePromptLink(router, store, location.href)
addEventListener("hashchange", redeem)
void store.getState().connect(loginCode)
store.getState().watch()

createRoot(document.getElementById("root")!, LOG_CRASHES).render(
  <StrictMode>
    <StoreContext.Provider value={store}>
      <RouterProvider router={router} />
    </StoreContext.Provider>
  </StrictMode>
)
