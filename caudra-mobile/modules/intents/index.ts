import { requireOptionalNativeModule, type EventSubscription } from "expo-modules-core"

/** A file another app shared, copied into this app's cache. */
export interface SharedFile {
  uri: string
  name: string
  mime: string
  size: number
}

/** Which limit or failure left a shared file out. */
export type ShareRefusal = "count" | "size" | "unreadable"

/** What another app shared with Caudra. */
export interface SharedContent {
  /** Names this share's copied files until `releaseShared` deletes them. */
  id: string
  text: string | null
  subject: string | null
  files: SharedFile[]
  refusal: ShareRefusal | null
}

export interface ShareLimits {
  maxFiles: number
  maxBytes: number
}

/** A launcher shortcut that opens `url`, one of the app's own links. */
export interface AppShortcut {
  id: string
  label: string
  url: string
}

interface IntentsModule {
  /** Answers the share that waits, copying no more than `limits` allow into a directory of its own, and forgets it. */
  takeShared(limits: ShareLimits): Promise<SharedContent | null>
  /** Deletes the files of share `id`, once nothing reads them any more. */
  releaseShared(id: string): void
  setShortcuts(shortcuts: AppShortcut[]): void
  /** Fires when a share arrives while the app runs; `takeShared` answers it. */
  addListener(event: "shared", listener: () => void): EventSubscription
}

/** Android's share and shortcut module; null elsewhere. */
export const intents = requireOptionalNativeModule<IntentsModule>("CaudraIntents")
