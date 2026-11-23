import { createAppStore, type AppStore, type StoreDeps } from "@/store"
import type { PageLocation } from "@/store/connect"

const PAGE: PageLocation = { protocol: "https:", host: "caudra.test", assign: () => undefined }

/** A store for component tests that never reaches a server. */
export function quietStore(deps: Partial<Pick<StoreDeps, "fetch" | "openSocket" | "storage" | "outbox">> = {}): AppStore {
  return createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
    page: PAGE,
    ...deps,
  })
}
