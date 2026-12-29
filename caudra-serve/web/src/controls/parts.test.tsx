import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { LiveSwitch } from "#web/controls/parts"
import { quietStore, seated } from "#web/test/seat"

const UNLOADED_SESSION = "ses_unloaded"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
let root: Root
afterEach(() => act(() => root.unmount()))

test("the switch of a session that is not loaded offers only to keep the model and effort", () => {
  const host = document.createElement("div")
  root = createRoot(host)
  act(() => root.render(seated(<LiveSwitch sessionId={UNLOADED_SESSION} ready={false} />, quietStore())))
  expect([...host.querySelectorAll("option")].map((option) => option.textContent)).toEqual(["Keep the model", "Keep the effort"])
})
