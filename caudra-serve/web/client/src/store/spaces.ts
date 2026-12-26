import type { StateCreator } from "zustand/vanilla"

import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { shared } from "@/lib/share"
import { spacesClient, type LimitEdit, type SpaceId, type SpaceItems, type SpacesClient, type SpacesView, type Written } from "@/spaces/api"
import { divided, spaceOf } from "@/spaces/model"
import type { ItemWords } from "@/spaces/text"
import type { AppState } from "@/store"
import { followsSpaces } from "@/store/nodes"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

/** Where the browser keeps the offer of a space that the user put off, followed by the id of the space. */
const PUT_OFF_KEY = "caudra-space-offer:"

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
  /** Hears that the spaces changed, which can change what the session list shows, and for a picked space what an open
   * search and the archive show. */
  hearSpaces: () => void
  /** The tools the server offers as the only ones of a space, once a chat asked, or null for none to show. */
  spaceOffers: Record<SpaceId, string[] | null>
  /** Asks for the offer of `space`, once for each `session`. */
  askSpaceOffer: (session: string, space: SpaceId) => Promise<void>
  /** Hides the offer of `space` in this browser until it holds other tools. */
  putOffSpaceOffer: (space: SpaceId) => void
  /** What a card in a chat asked to allow or to block, while the dialog is open. The card may leave the page before that
   * closes. `saved` runs once the edit is saved. */
  limitQuestion: { edit: LimitEdit; words: ItemWords; saved?: () => void } | null
  /** What such dialogs saved, by `JSON.stringify` of the edit, for every card about the same thing. */
  limitAnswers: Record<string, Written>
  askAboutLimit: (question: NonNullable<SpacesState["limitQuestion"]>) => void
  /** Closes the dialog, with what it saved unless the user left it. */
  settleLimitQuestion: (written?: Written) => void
}

/** The spaces of this server where they hold on `node`, or null. */
export function spacesOn(state: Pick<AppState, "nodeListing" | "spaces">, node: NodeId | undefined): SpacesView | null {
  return node !== undefined && followsSpaces(state, node) ? state.spaces : null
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
    const asked = new Set<string>()
    const showOffer = (space: SpaceId, tools: string[] | null) => set(({ spaceOffers }) => ({ spaceOffers: { ...spaceOffers, [space]: tools } }))
    const refreshSpaces = inOrder(
      client.spaces,
      (spaces) => {
        set({ spaces: shared(get().spaces, spaces), spacesError: null })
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
        const { group, space, search, archived, archiveLoading, hearSessions, searchSessions, showArchived } = get()
        hearSessions(group === null ? SELF_NODE : nodeOf(group))
        if (space === null) return
        if (search !== null) void searchSessions(search.words)
        if (archived !== null || archiveLoading) void showArchived()
      },
      spaceOffers: {},
      askSpaceOffer: async (session, space) => {
        if (asked.has(session)) return
        asked.add(session)
        const { offer } = await client.activity(space).catch(() => ({ offer: null }))
        const isPutOff = offer !== null && storage.getItem(PUT_OFF_KEY + space) === JSON.stringify(offer.tools)
        showOffer(space, offer === null || isPutOff ? null : offer.tools)
      },
      putOffSpaceOffer: (space) => {
        try {
          storage.setItem(PUT_OFF_KEY + space, JSON.stringify(get().spaceOffers[space]))
        } catch {
          // Private browsing and full storage hide the offer for this page only.
        }
        showOffer(space, null)
      },
      limitQuestion: null,
      limitAnswers: {},
      askAboutLimit: (limitQuestion) => set({ limitQuestion }),
      settleLimitQuestion: (written) => {
        const { limitQuestion, limitAnswers } = get()
        set({ limitQuestion: null, ...(written && { limitAnswers: { ...limitAnswers, [JSON.stringify(limitQuestion?.edit)]: written } }) })
        if (written) limitQuestion?.saved?.()
      },
    }
  }
}
