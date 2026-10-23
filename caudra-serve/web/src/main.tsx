import { setNonce } from "get-nonce"
import { StrictMode } from "react"
import { createRoot } from "react-dom/client"

import "./index.css"
import { App } from "@/App"
import { takeLoginCode } from "@/lib/login-link"
import { createShellStore, ShellContext } from "@/store"

const styleNonce = document.querySelector<HTMLMetaElement>(
  'meta[property="csp-nonce"]'
)?.nonce
if (styleNonce) {
  setNonce(styleNonce)
}

const shell = createShellStore(
  (path, init) => fetch(path, init),
  localStorage
)
const redeem = () => void shell.getState().connect(takeLoginCode())
addEventListener("hashchange", redeem)
redeem()
shell.getState().watch()

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <ShellContext.Provider value={shell}>
      <App />
    </ShellContext.Provider>
  </StrictMode>
)
