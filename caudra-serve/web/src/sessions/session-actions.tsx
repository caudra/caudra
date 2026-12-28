import { cn } from "cn"
import {
  ArchiveIcon,
  ArchiveRestoreIcon,
  ArrowDownIcon,
  ArrowUpIcon,
  Columns2Icon,
  CopyIcon,
  ExternalLinkIcon,
  GitForkIcon,
  LinkIcon,
  LoaderCircleIcon,
  MessageSquarePlusIcon,
  MessagesSquareIcon,
  PencilIcon,
  PinIcon,
  PinOffIcon,
  SquareTerminalIcon,
  Trash2Icon,
} from "lucide-react"
import { useRouter } from "@tanstack/react-router"
import { DropdownMenu } from "radix-ui"
import { lazy, Suspense, useContext, useState } from "react"

import { useSessionWorktree } from "#web/board/use-board"
import { newestShell, type ChatTarget } from "@/chat/reveal"
import { useSidebar } from "#web/components/ui/sidebar"
import { pageAddress, pageNamed, usePickedSpace } from "#web/spaces/space-pages"
import type { ListedSession } from "@/sessions/api"
import type { ForcedHostAction } from "@/sessions/hosts"
import { useRevealInChat } from "#web/sessions/reveal"
import { deleteItemLabel, DeleteSessionsDialog, HELD_IN_TERMINAL, useAnyHeldInTerminal } from "#web/sessions/delete-sessions"
import { ForceSessionHost, HostMenuItems } from "#web/sessions/host-menu-items"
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
import { sessionSpace } from "@/spaces/scope"
import { machineReachable, useApp, webhooksOn, withheld } from "@/store"
import { copy } from "#web/lib/clipboard"

const SessionCardPicker = lazy(() => import("#web/board/session-card-picker"))

export const OPEN_IN_CHAT_TAB = "Open in new chat tab"
export const OPEN_BESIDE = "Open to the side"
export const SHOW_IN_MESSAGING = "Show in Agents and topics"
const OPEN_IN_BROWSER_TAB = "Open in new browser tab"
const MENU_ITEM =
  "flex min-h-11 items-center gap-2 rounded-sm px-3 text-sm outline-none focus:bg-accent data-disabled:opacity-40 [&_svg]:size-4 [&_svg]:shrink-0"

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
  const routesMail = useApp(webhooksOn)
  const picked = usePickedSpace()
  const home = useApp((state) => sessionSpace(state, session))
  const router = useRouter({ warn: false })
  const blocked = busy || !reachable
  const { isMobile, setOpenMobile } = useSidebar()
  const { move, first, last } = usePinMove(session)
  const tree = useSessionWorktree(session)
  const [linking, setLinking] = useState(false)
  const [deleting, setDeleting] = useState<ListedSession[] | null>(null)
  const [forcing, setForcing] = useState<ForcedHostAction | null>(null)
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
            <MessageSquarePlusIcon aria-hidden />
            {OPEN_IN_CHAT_TAB}
          </DropdownMenu.Item>
          {!isMobile && (
            <DropdownMenu.Item className={MENU_ITEM} onSelect={() => open(session, { split: "right", beside: pane })}>
              <Columns2Icon aria-hidden />
              {OPEN_BESIDE}
            </DropdownMenu.Item>
          )}
          <DropdownMenu.Separator className="my-1 h-px bg-border" />
          {(subagents.length > 0 || more > 0 || shells > 0) && (
            <>
              {subagents.map((subagent) => (
                <DropdownMenu.Item
                  key={subagent.id}
                  className={MENU_ITEM}
                  onSelect={() => reveal({ kind: "subagent", id: subagent.id })}
                  data-testid="menu-subagent"
                >
                  <LoaderCircleIcon aria-hidden className="animate-spin" />
                  <span className="truncate">{subagent.name}</span>
                </DropdownMenu.Item>
              ))}
              {more > 0 && <DropdownMenu.Label className="px-3 py-1 pl-9 text-xs text-muted-foreground">{moreSubagents(more)}</DropdownMenu.Label>}
              {shells > 0 && (
                <DropdownMenu.Item className={MENU_ITEM} onSelect={() => reveal({ kind: "shell", shell: newestShell(status) })} data-testid="menu-shells">
                  <SquareTerminalIcon aria-hidden />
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
            {session.pinned ? <PinOffIcon aria-hidden /> : <PinIcon aria-hidden />}
            {session.pinned ? "Unpin" : "Pin"}
          </DropdownMenu.Item>
          {session.pinned && (
            <>
              <DropdownMenu.Item className={MENU_ITEM} disabled={blocked || first} onSelect={() => move(-1)}>
                <ArrowUpIcon aria-hidden />
                Move pin up
              </DropdownMenu.Item>
              <DropdownMenu.Item className={MENU_ITEM} disabled={blocked || last} onSelect={() => move(1)}>
                <ArrowDownIcon aria-hidden />
                Move pin down
              </DropdownMenu.Item>
            </>
          )}
          <DropdownMenu.Item className={MENU_ITEM} disabled={blocked} onSelect={() => setRenaming(true)}>
            <PencilIcon aria-hidden />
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
            {session.archivedAt == null ? <ArchiveIcon aria-hidden /> : <ArchiveRestoreIcon aria-hidden />}
            {session.archivedAt == null ? ARCHIVE : "Unarchive"}
          </DropdownMenu.Item>
          <DropdownMenu.Item
            className={cn(MENU_ITEM, "text-destructive")}
            disabled={blocked || held}
            onSelect={() => setDeleting(together)}
            data-testid="delete-session"
          >
            <Trash2Icon aria-hidden />
            {deleteItemLabel(together.length)}
            {held && <span className="ml-auto text-xs text-muted-foreground">{HELD_IN_TERMINAL}</span>}
          </DropdownMenu.Item>
          {tree && (
            <DropdownMenu.Item className={MENU_ITEM} disabled={!reachable} onSelect={() => setLinking(true)}>
              <LinkIcon aria-hidden />
              Link to card…
            </DropdownMenu.Item>
          )}
          {routesMail && router && (
            <DropdownMenu.Item
              className={MENU_ITEM}
              onSelect={() => {
                void router.navigate({ to: pageAddress(pageNamed("agents"), picked && home), search: { view: "participants", session: session.id } })
                if (isMobile) setOpenMobile(false)
              }}
              data-testid="session-messaging"
            >
              <MessagesSquareIcon aria-hidden />
              {SHOW_IN_MESSAGING}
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
              <GitForkIcon aria-hidden />
              Fork
            </DropdownMenu.Item>
          )}
          <HostMenuItems session={session} itemClass={MENU_ITEM} force={setForcing} />
          <DropdownMenu.Separator className="my-1 h-px bg-border" />
          <DropdownMenu.Item
            className={MENU_ITEM}
            onSelect={() =>
              copy(new URL(href, location.origin).href, "Session link")
            }
          >
            <CopyIcon aria-hidden />
            Copy link
          </DropdownMenu.Item>
          <DropdownMenu.Item asChild className={MENU_ITEM}>
            <a href={href} target="_blank" rel="noopener noreferrer">
              <ExternalLinkIcon aria-hidden />
              {OPEN_IN_BROWSER_TAB}
            </a>
          </DropdownMenu.Item>
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
      {deleting && <DeleteSessionsDialog rows={deleting} close={() => setDeleting(null)} />}
      {forcing && <ForceSessionHost session={session} action={forcing} close={() => setForcing(null)} />}
      {linking && tree && <Suspense fallback={null}><SessionCardPicker tree={tree} session={session.id} close={() => setLinking(false)} /></Suspense>}
    </>
  )
}
