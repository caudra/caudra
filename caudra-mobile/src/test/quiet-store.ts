import { createAppStore, type AppStore } from "@/store"
import type { PageLocation } from "@/store/connect"

const PAGE: PageLocation = { protocol: "https:", host: "caudra.test", assign: () => undefined }

/** A store for component tests that never reaches a server. */
export function quietStore(): AppStore {
  return createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
    page: PAGE,
  })
}
