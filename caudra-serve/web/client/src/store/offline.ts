import type { StateCreator } from "zustand/vanilla"

import type { StoredText } from "@/chat/outbox"
import { readSnapshot, takeSnapshot, type Snapshot } from "@/sessions/snapshot"
import type { AppState } from "@/store"

export interface OfflineState {
  /** What the app last saved of this server, which shows until the server answers. */
  savedCopy: Snapshot | null
  /** Saves the session list and the latest transcripts, where the app keeps a copy. */
  saveSnapshot: () => void
  /** Shows the saved transcript of `sessionId` while nothing shows it, then loads it. False when none is saved. */
  openSavedCopy: (sessionId: string) => boolean
  /** Drops the saved copy and the held prompts from memory, once the files that kept them are gone. */
  forgetOffline: () => void
}

function readCopy(cache: StoredText | undefined): Snapshot | null {
  try {
    return readSnapshot(cache?.read() ?? null)
  } catch (error) {
    console.warn("Caudra could not read the copy it saved", error)
    return null
  }
}

/** The copy of the server the app keeps where `cache` stores it; the web keeps none. */
export function createOfflineSlice(cache: StoredText | undefined): StateCreator<AppState, [], [], OfflineState> {
  return (set, get) => ({
    savedCopy: readCopy(cache),
    saveSnapshot: () => {
      if (cache === undefined) return
      const { snapshot, text } = takeSnapshot(get(), get().savedCopy, Date.now())
      try {
        cache.write(text)
        set({ savedCopy: snapshot })
      } catch (error) {
        console.warn("Caudra could not save a copy of the server", error)
      }
    },
    openSavedCopy: (sessionId) => {
      const saved = get().savedCopy?.transcripts.find((session) => session.id === sessionId)
      if (saved === undefined || get().sessions[sessionId] !== undefined) return false
      get().openSaved(saved)
      return true
    },
    forgetOffline: () => set({ savedCopy: null, outbox: [] }),
  })
}
