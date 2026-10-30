import "@/lib/zod-jitless"
import { setNonce } from "get-nonce"
import { StrictMode } from "react"
import { createRoot } from "react-dom/client"

import "./index.css"
import { App } from "@/App"
import { openAcpSocket, socketUrl } from "@/acp/socket"
import { locationRoute } from "@/lib/session-route"
import { takeLoginCode } from "@/lib/login-link"
import { randomId } from "@/lib/random-id"
import { createAppStore, StoreContext } from "@/store"

const styleNonce = document.querySelector<HTMLMetaElement>(
  'meta[property="csp-nonce"]'
)?.nonce
if (styleNonce) {
  setNonce(styleNonce)
}

const store = createAppStore({
  fetch: (path, init) => fetch(path, init),
  storage: localStorage,
  tabStorage: sessionStorage,
  openSocket: (ticket) => openAcpSocket(socketUrl(location), ticket),
  route: locationRoute(),
  schedule: (flush) => requestAnimationFrame(flush),
  newPromptId: randomId,
  setTimeout: (run, ms) => {
    const timer = setTimeout(run, ms)
    return () => clearTimeout(timer)
  },
})
const redeem = () => void store.getState().connect(takeLoginCode())
addEventListener("hashchange", redeem)
redeem()
store.getState().watch()

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <StoreContext.Provider value={store}>
      <App />
    </StoreContext.Provider>
  </StrictMode>
)
