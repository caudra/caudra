import type { StateCreator } from "zustand/vanilla"

import { nodeOf, SELF_NODE } from "@/lib/node"
import { spacesClient, type SpaceItems, type SpacesClient, type SpacesView } from "@/spaces/api"
import { divided, spaceOf } from "@/spaces/model"
import type { AppState } from "@/store"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

export interface SpacesState {
  spacesClient: SpacesClient
  /** The spaces, once the event stream told of them or a page that shows them read them. */
  spaces: SpacesView | null
  spacesError: string | null
  /** What each space holds, once a page that shows it read it. */
  spaceItems: SpaceItems | null
  spaceItemsError: string | null
  /** Reads the spaces. Once it resolves, `spaces` is at least as new as the call. */
  refreshSpaces: () => Promise<void>
  refreshSpaceItems: () => Promise<void>
  /** Reads the spaces now and whenever a session stops working, as it spent something, until the returned stop. */
  watchSpaces: () => () => void
  /** Hears that the spaces changed, which can change what the session list shows. */
  hearSpaces: () => void
}

/** Runs `read` and hands on what it gave, unless a read that began later already did. */
function inOrder<T>(read: () => Promise<T>, landed: (value: T) => void, failed: (error: unknown) => void): () => Promise<void> {
  let begun = 0
  let shown = 0
  return async () => {
    const attempt = ++begun
    const show = (land: () => void) => {
      if (attempt < shown) return
      shown = attempt
      land()
    }
    await read().then((value) => show(() => landed(value)), (error: unknown) => show(() => failed(error)))
  }
}

export function createSpacesSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], SpacesState> {
  return (set, get, store) => {
    const client = spacesClient(fetch, storage)
    const refreshSpaces = inOrder(
      client.spaces,
      (spaces) => {
        set({ spaces, spacesError: null })
        const { space, pickProject } = get()
        if (space !== null && !(divided(spaces) && spaceOf(spaces, space))) pickProject(null)
      },
      (error) => set({ spacesError: failureText(error, get().refresh) }),
    )
    return {
      spacesClient: client,
      spaces: null,
      spacesError: null,
      spaceItems: null,
      spaceItemsError: null,
      refreshSpaces,
      refreshSpaceItems: inOrder(
        client.items,
        (spaceItems) => set({ spaceItems, spaceItemsError: null }),
        (error) => set({ spaceItemsError: failureText(error, get().refresh) }),
      ),
      watchSpaces: () => {
        void refreshSpaces()
        let working = get().workingOrder
        return store.subscribe(({ workingOrder }) => {
          if (working.some((id) => !workingOrder.includes(id))) void refreshSpaces()
          working = workingOrder
        })
      },
      hearSpaces: () => {
        void refreshSpaces()
        const { group, hearSessions } = get()
        hearSessions(group === null ? SELF_NODE : nodeOf(group))
      },
    }
  }
}
