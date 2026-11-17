import { expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot } from "react-dom/client"

import { useFork } from "@/sessions/fork-button"
import { createAppStore, StoreContext } from "@/store"

const MESSAGE_ID = "msg_0nj8mg2eek5xyz0nrz1k90mb9t"
const SOURCE_SESSION = "source"
globalThis.IS_REACT_ACT_ENVIRONMENT = true

function ForkProbe({ messageKey }: { messageKey: string }) {
  const { ready, fork } = useFork(SOURCE_SESSION, messageKey)
  return <button disabled={!ready} onClick={fork} />
}

test.each([`user:${MESSAGE_ID}`, "prompt:unsaved-client-id"])(
  "fork uses a saved live or replayed group id, never an optimistic prompt id (%s)",
  async (messageKey) => {
    const fork = mock(async (_id: string, _message: string | undefined) => undefined)
    const store = createAppStore({
      fetch: async () => Response.json({}),
      storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
      openSocket: () => new Promise(() => undefined),
      route: { read: () => null, write: () => undefined },
      schedule: queueMicrotask,
      newPromptId: () => "prompt",
      setTimeout: () => () => undefined,
    })
    store.setState({ activeSessionId: "another-session", forkSession: fork })
    const container = document.createElement("div")
    document.body.append(container)
    const root = createRoot(container)
    try {
      await act(async () =>
        root.render(
          <StoreContext.Provider value={store}>
            <ForkProbe messageKey={messageKey} />
          </StoreContext.Provider>
        )
      )
      const button = container.querySelector<HTMLButtonElement>("button")!
      expect(button.disabled).toBe(messageKey.startsWith("prompt:"))
      await act(async () => {
        button.click()
      })
      if (messageKey.startsWith("user:"))
        expect(fork).toHaveBeenCalledWith(SOURCE_SESSION, MESSAGE_ID, undefined)
      else expect(fork).not.toHaveBeenCalled()
    } finally {
      await act(async () => root.unmount())
      container.remove()
    }
  }
)
