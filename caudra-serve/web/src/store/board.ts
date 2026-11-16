import { toast } from "sonner"
import type { StateCreator } from "zustand/vanilla"

import { boardApi } from "@/board/api"
import { tabId, worktreeRef, type CenterTab, type TabId, type WorktreeRef } from "@/center/model"
import { randomId } from "@/lib/random-id"
import type { AppState } from "@/store"
import { DEVICE_TOKEN, failureText, type Fetch, type TokenStorage } from "@/store/shell"
import { workbenchClient } from "@/workbench/client"

/** A card a session is started from: the board it is on and the card. */
export interface CardOrigin {
  worktree: WorktreeRef
  card: string
}

export interface BoardState {
  /** The card each board tab is asked to open, by the tab's id. */
  boardCardRequests: Record<TabId, string>
  /** Shows the board of `worktree` with `card` open. */
  openBoardCard: (worktree: WorktreeRef, card: string) => void
  /** Forgets the card board tab `tab` was asked to open, once it opened it. */
  tookBoardCard: (tab: TabId) => void
  /** New chats started from a card, by their tab, with the draft their session starts with. */
  cardLaunches: Record<TabId, CardOrigin & { text: string }>
  /** Opens a new chat in `cwd` whose session starts from `origin`'s card with `text` as its draft. */
  launchFromCard: (origin: CardOrigin, cwd: string, text: string) => void
  /** Gives the session chat `tab` started its card's draft, and links it once its node saves it. */
  launchedSession: (tab: TabId, session: string) => void
  /** Sessions started from a card that their node has not saved yet, by session id. */
  cardLinks: Record<string, CardOrigin>
  /** Links each session in {@link cardLinks} its node has saved to its card. */
  linkSavedLaunches: () => void
}

export function createBoardSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], BoardState> {
  return (set, get) => {
    const link = ({ worktree, card }: CardOrigin, session: string) => {
      const client = workbenchClient(worktree.worktree, { node: worktree.node, instance: worktree.instance, token: () => storage.getItem(DEVICE_TOKEN), fetch })
      boardApi(client).linkSession(card, session, true).catch((error: unknown) => {
        const text = failureText(error, get().refresh)
        if (text !== null) toast.error(text)
      })
    }
    return {
      boardCardRequests: {},
      openBoardCard: (worktree, card) => {
        const tab: CenterTab = { kind: "board", ...worktreeRef(worktree) }
        get().openCenterTab(tab, { focus: true })
        set({ boardCardRequests: { ...get().boardCardRequests, [tabId(tab)]: card } })
      },
      tookBoardCard: (tab) => {
        const { [tab]: _taken, ...rest } = get().boardCardRequests
        set({ boardCardRequests: rest })
      },
      cardLaunches: {},
      launchFromCard: (origin, cwd, text) => {
        const tab: CenterTab = { kind: "chat-new", nonce: randomId(), node: origin.worktree.node, cwd }
        set({ cardLaunches: { ...get().cardLaunches, [tabId(tab)]: { ...origin, text } } })
        get().openCenterTab(tab, { focus: true })
      },
      launchedSession: (tab, session) => {
        const { [tab]: launch, ...rest } = get().cardLaunches
        if (launch === undefined) return
        const { text, ...origin } = launch
        set({ cardLaunches: rest, cardLinks: { ...get().cardLinks, [session]: origin } })
        get().setDraft(session, { text, attachments: [] })
      },
      cardLinks: {},
      linkSavedLaunches: () => {
        const { cardLinks, statuses } = get()
        const saved = Object.keys(cardLinks).filter((session) => statuses[session]?.saved === true)
        if (saved.length === 0) return
        set({ cardLinks: Object.fromEntries(Object.entries(cardLinks).filter(([session]) => !saved.includes(session))) })
        for (const session of saved) link(cardLinks[session]!, session)
      },
    }
  }
}
