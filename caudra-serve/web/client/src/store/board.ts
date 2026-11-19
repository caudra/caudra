import { z } from "zod"
import type { StateCreator } from "zustand/vanilla"

import { boardApi } from "@/board/api"
import { tabId, worktreeRef, type CenterTab, type TabId, type WorktreeRef } from "@/center/model"
import { nodeIdSchema } from "@/lib/node"
import type { Notifier } from "@/lib/notifier"
import { randomId } from "@/lib/random-id"
import type { AppState } from "@/store"
import { DEVICE_TOKEN, failureText, type Fetch, type TokenStorage } from "@/store/shell"
import { WorkbenchError, workbenchClient } from "@/workbench/client"

export const CARD_LINKS_KEY = "caudra-card-links"
/** How long a started session's link waits for its node to save the session. */
export const CARD_LINK_TTL_MS = 24 * 60 * 60 * 1000
/** Refusals below this status say the link can never be made, so it is dropped. */
const SERVER_ERROR_STATUS = 500

const pendingLinkSchema = z.object({
  worktree: z.object({ node: nodeIdSchema, instance: z.string().min(1).optional(), worktree: z.string().min(1) }),
  card: z.string().min(1),
  at: z.number(),
})

/** A card a session is started from: the board it is on and the card. */
export interface CardOrigin {
  worktree: WorktreeRef
  card: string
}

/** A card a started session waits to be linked to, since `at`. */
export type PendingLink = CardOrigin & { at: number }

/** The links this browser still owes, less those older than {@link CARD_LINK_TTL_MS}. */
function storedLinks(storage: TokenStorage, now: number): Record<string, PendingLink> {
  try {
    const stored = z.record(z.string(), pendingLinkSchema).safeParse(JSON.parse(storage.getItem(CARD_LINKS_KEY) ?? "{}"))
    return stored.success ? Object.fromEntries(Object.entries(stored.data).filter(([, link]) => now - link.at < CARD_LINK_TTL_MS)) : {}
  } catch {
    return {}
  }
}

export interface BoardState {
  /** The card each board tab is asked to open, by the tab's id. */
  boardCardRequests: Record<TabId, string>
  /** Shows the board of `worktree` with `card` open. */
  openBoardCard: (worktree: WorktreeRef, card: string) => void
  /** Forgets the card board tab `tab` was asked to open, once it opened it. */
  tookBoardCard: (tab: TabId) => void
  /** New session tabs opened from a card, by their tab, with the prompt they offer. */
  cardLaunches: Record<TabId, CardOrigin & { text: string }>
  /** Opens a new session tab in `cwd` whose session starts from `origin`'s card, offering `text` as its prompt. */
  launchFromCard: (origin: CardOrigin, cwd: string, text: string) => void
  /** Links the session new session tab `tab` started to its card once its node saves it. */
  launchedSession: (tab: TabId, session: string) => void
  /** Links `session`, started from `origin`'s card outside a new session tab, to the card once its node saves it. */
  owesCardLink: (origin: CardOrigin, session: string) => void
  /** The workbench API of `worktree`, on its node and instance. */
  worktreeClient: (worktree: WorktreeRef) => WorktreeClient
  /** Sessions started from a card that the server has not linked yet, by
   * session id, kept across reloads until it does. */
  cardLinks: Record<string, PendingLink>
  /** Links each session in {@link cardLinks} its node has saved, by its
   * status or a session list naming it, to its card. One that fails for
   * want of the server stays for the next try. */
  linkSavedLaunches: () => void
  /** Stops owing `session` a link to its card, as when it is deleted. */
  forgetCardLink: (session: string) => void
}

export type WorktreeClient = ReturnType<typeof workbenchClient>

export function createBoardSlice(fetch: Fetch, storage: TokenStorage, notify: Notifier): StateCreator<AppState, [], [], BoardState> {
  return (set, get) => {
    const linking = new Set<string>()
    const keep = (cardLinks: Record<string, PendingLink>) => {
      set({ cardLinks })
      try {
        storage.setItem(CARD_LINKS_KEY, JSON.stringify(cardLinks))
      } catch (error) {
        console.debug("Caudra could not keep the links it owes", error)
      }
    }
    const forget = (session: string) => {
      if (!Object.hasOwn(get().cardLinks, session)) return
      const { [session]: _linked, ...rest } = get().cardLinks
      keep(rest)
    }
    const worktreeClient = ({ worktree, node, instance }: WorktreeRef) =>
      workbenchClient(worktree, { node, instance, token: () => storage.getItem(DEVICE_TOKEN), fetch })
    const owe = (origin: CardOrigin, session: string) => keep({ ...get().cardLinks, [session]: { ...origin, at: Date.now() } })
    const link = async ({ worktree, card }: CardOrigin, session: string) => {
      try {
        await boardApi(worktreeClient(worktree)).linkSession(card, session, true)
        forget(session)
      } catch (error) {
        const refused = error instanceof WorkbenchError && error.status < SERVER_ERROR_STATUS
        if (refused) forget(session)
        const text = failureText(error, get().refresh)
        if (refused && text !== null) notify.error(text)
        else console.debug("Caudra will link the session to its card again", error)
      }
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
        const { node, instance } = origin.worktree
        const tab: CenterTab = { kind: "chat-new", nonce: randomId(), node, ...(instance === undefined ? {} : { instance }), cwd }
        set({ cardLaunches: { ...get().cardLaunches, [tabId(tab)]: { ...origin, text } } })
        get().openCenterTab(tab, { focus: true })
      },
      launchedSession: (tab, session) => {
        const { [tab]: launch, ...rest } = get().cardLaunches
        if (launch === undefined) return
        const { text: _text, ...origin } = launch
        set({ cardLaunches: rest })
        owe(origin, session)
      },
      owesCardLink: owe,
      worktreeClient,
      cardLinks: storedLinks(storage, Date.now()),
      linkSavedLaunches: () => {
        const { cardLinks, statuses, known } = get()
        for (const [session, pending] of Object.entries(cardLinks)) {
          if (linking.has(session) || (statuses[session]?.saved !== true && known[session] === undefined)) continue
          linking.add(session)
          void link(pending, session).finally(() => linking.delete(session))
        }
      },
      forgetCardLink: forget,
    }
  }
}
