import { cn } from "cn"
import { LoaderCircleIcon, SquareTerminalIcon } from "lucide-react"
import { DropdownMenu } from "radix-ui"
import { lazy, Suspense, useContext, useState } from "react"

import { useSessionWorktree } from "#web/board/use-board"
import { newestShell, type ChatTarget } from "@/chat/reveal"
import { useSidebar } from "#web/components/ui/sidebar"
import type { ListedSession } from "@/sessions/api"
import { useRevealInChat } from "#web/sessions/reveal"
import { deleteItemLabel, DeleteSessionsDialog, HELD_IN_TERMINAL, useAnyHeldInTerminal } from "#web/sessions/delete-sessions"
import { SelectionContext } from "#web/sessions/selection"
import {
  actionFailed,
  ARCHIVE,
  SESSION_ARCHIVED,
  usePinMove,
} from "#web/sessions/session-row"
import { moreSubagents, shellsLabel, useSessionStatus } from "#web/status/session-status"
import { nodeOf } from "@/lib/node"
import { FORK_FEATURE } from "@/acp/composer"
import { machineReachable, useApp, withheld } from "@/store"
import { copy } from "#web/lib/clipboard"

const SessionCardPicker = lazy(() => import("#web/board/session-card-picker"))

export const OPEN_IN_CHAT_TAB = "Open in new chat tab"
export const OPEN_BESIDE = "Open to the side"
const OPEN_IN_BROWSER_TAB = "Open in new browser tab"
const MENU_ITEM =
  "flex min-h-11 items-center rounded-sm px-3 text-sm outline-none focus:bg-accent data-disabled:opacity-40"

/** The items of a session row's actions menu, which the row's menu root opens. */
export default function SessionMenu({
  session,
  renaming,
  setRenaming,
}: {
  session: ListedSession
  renaming: boolean
  setRenaming: (renaming: boolean) => void
}) {
  const change = useApp((state) => state.changeSession)
  const fork = useApp((state) => state.forkSession)
  const open = useApp((state) => state.open)
  const pane = useApp((state) => state.center.activeGroup)
  const busy = useApp((state) => state.sessionActionBusy)
  const reachable = useApp((state) => machineReachable(state, nodeOf(session), session.id))
  const forkWithheld = useApp((state) => withheld(state, session.id, FORK_FEATURE))
  const blocked = busy || !reachable
  const { isMobile, setOpenMobile } = useSidebar()
  const { move, first, last } = usePinMove(session)
  const tree = useSessionWorktree(session)
  const [linking, setLinking] = useState(false)
  const [deleting, setDeleting] = useState<ListedSession[] | null>(null)
  const chosen = useContext(SelectionContext)?.chosen ?? []
  const together = chosen.length > 1 && chosen.some((row) => row.id === session.id) ? chosen : [session]
  const held = useAnyHeldInTerminal(together)
  const href = `/sessions/${encodeURIComponent(session.id)}`
  const status = useSessionStatus(session.id)
  const subagents = status?.subagents ?? []
  const more = status?.more ?? 0
  const shells = status?.shells ?? 0
  const revealInChat = useRevealInChat()
  const reveal = (target: ChatTarget) => {
    revealInChat(session, target)
    if (isMobile) setOpenMobile(false)
  }
  return (
    <>
      <DropdownMenu.Portal>
        <DropdownMenu.Content
          align="end"
          sideOffset={4}
          className="z-50 min-w-48 rounded-lg border bg-popover p-1 text-popover-foreground shadow-lg"
          onCloseAutoFocus={(event) => {
            if (renaming) event.preventDefault()
          }}
        >
          <DropdownMenu.Item
            className={MENU_ITEM}
            onSelect={() => {
              open(session, "tab")
              if (isMobile) setOpenMobile(false)
            }}
          >
            {OPEN_IN_CHAT_TAB}
          </DropdownMenu.Item>
          {!isMobile && (
            <DropdownMenu.Item className={MENU_ITEM} onSelect={() => open(session, { split: "right", beside: pane })}>
              {OPEN_BESIDE}
            </DropdownMenu.Item>
          )}
          <DropdownMenu.Separator className="my-1 h-px bg-border" />
          {(subagents.length > 0 || more > 0 || shells > 0) && (
            <>
              {subagents.map((subagent) => (
                <DropdownMenu.Item
                  key={subagent.id}
                  className={cn(MENU_ITEM, "gap-2")}
                  onSelect={() => reveal({ kind: "subagent", id: subagent.id })}
                  data-testid="menu-subagent"
                >
                  <LoaderCircleIcon aria-hidden className="size-4 shrink-0 animate-spin" />
                  <span className="truncate">{subagent.name}</span>
                </DropdownMenu.Item>
              ))}
              {more > 0 && <DropdownMenu.Label className="px-3 py-1 pl-9 text-xs text-muted-foreground">{moreSubagents(more)}</DropdownMenu.Label>}
              {shells > 0 && (
                <DropdownMenu.Item className={cn(MENU_ITEM, "gap-2")} onSelect={() => reveal({ kind: "shell", shell: newestShell(status) })} data-testid="menu-shells">
                  <SquareTerminalIcon aria-hidden className="size-4 shrink-0" />
                  {shellsLabel(shells)}
                </DropdownMenu.Item>
              )}
              <DropdownMenu.Separator className="my-1 h-px bg-border" />
            </>
          )}
          <DropdownMenu.Item
            className={MENU_ITEM}
            disabled={blocked}
            onSelect={() =>
              void change(
                session,
                { pinned: !session.pinned },
                session.pinned ? "Session unpinned" : "Session pinned"
              ).catch(actionFailed)
            }
          >
            {session.pinned ? "Unpin" : "Pin"}
          </DropdownMenu.Item>
          {session.pinned && (
            <>
              <DropdownMenu.Item className={MENU_ITEM} disabled={blocked || first} onSelect={() => move(-1)}>
                Move pin up
              </DropdownMenu.Item>
              <DropdownMenu.Item className={MENU_ITEM} disabled={blocked || last} onSelect={() => move(1)}>
                Move pin down
              </DropdownMenu.Item>
            </>
          )}
          <DropdownMenu.Item className={MENU_ITEM} disabled={blocked} onSelect={() => setRenaming(true)}>
            Rename
          </DropdownMenu.Item>
          <DropdownMenu.Item
            className={MENU_ITEM}
            disabled={blocked}
            onSelect={() =>
              void change(
                session,
                { archived: session.archivedAt == null },
                session.archivedAt == null ? SESSION_ARCHIVED : "Session restored"
              ).catch(actionFailed)
            }
          >
            {session.archivedAt == null ? ARCHIVE : "Unarchive"}
          </DropdownMenu.Item>
          <DropdownMenu.Item
            className={cn(MENU_ITEM, "gap-3 text-destructive")}
            disabled={blocked || held}
            onSelect={() => setDeleting(together)}
            data-testid="delete-session"
          >
            {deleteItemLabel(together.length)}
            {held && <span className="ml-auto text-xs text-muted-foreground">{HELD_IN_TERMINAL}</span>}
          </DropdownMenu.Item>
          {tree && (
            <DropdownMenu.Item className={MENU_ITEM} disabled={!reachable} onSelect={() => setLinking(true)}>
              Link to card…
            </DropdownMenu.Item>
          )}
          {!forkWithheld && (
            <DropdownMenu.Item
              className={MENU_ITEM}
              disabled={!reachable}
              onSelect={() => {
                void fork(session.id, undefined, isMobile ? "tab" : undefined)
                  .then(() => {
                    if (isMobile) setOpenMobile(false)
                  })
                  .catch(actionFailed)
              }}
            >
              Fork
            </DropdownMenu.Item>
          )}
          <DropdownMenu.Separator className="my-1 h-px bg-border" />
          <DropdownMenu.Item
            className={MENU_ITEM}
            onSelect={() =>
              copy(new URL(href, location.origin).href, "Session link")
            }
          >
            Copy link
          </DropdownMenu.Item>
          <DropdownMenu.Item asChild className={MENU_ITEM}>
            <a href={href} target="_blank" rel="noopener noreferrer">
              {OPEN_IN_BROWSER_TAB}
            </a>
          </DropdownMenu.Item>
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
      {deleting && <DeleteSessionsDialog rows={deleting} close={() => setDeleting(null)} />}
      {linking && tree && <Suspense fallback={null}><SessionCardPicker tree={tree} session={session.id} close={() => setLinking(false)} /></Suspense>}
    </>
  )
}
