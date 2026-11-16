import { DropdownMenu } from "radix-ui"
import { lazy, Suspense, useState, type ReactNode } from "react"

import { useSessionWorktree } from "@/board/use-board"

import { SidebarMenuItem, useSidebar } from "@/components/ui/sidebar"
import { useCoarsePointer } from "@/hooks/use-mobile"
import { HOLD_FOR_MENU, useLongPress } from "@/lib/long-press"
import type { ListedSession } from "@/sessions/api"
import { pinOrder } from "@/sessions/organization"
import RenameSession from "@/sessions/rename-form"
import {
  actionFailed,
  ActionsTrigger,
  ARCHIVE,
  ArchiveButton,
  OpenSubagents,
  PIN_DRAG_TYPE,
  SESSION_ARCHIVED,
  useSessionLabel,
} from "@/sessions/session-row"
import { nodeOf } from "@/lib/node"
import { FORK_FEATURE } from "@/acp/composer"
import { machineReachable, useApp, withheld } from "@/store"
import { copy } from "@/lib/clipboard"

const SessionCardPicker = lazy(() => import("@/board/session-card-picker"))

export const OPEN_IN_CHAT_TAB = "Open in new chat tab"
export const OPEN_BESIDE = "Open to the side"
const OPEN_IN_BROWSER_TAB = "Open in new browser tab"
const MENU_ITEM =
  "flex min-h-11 items-center rounded-sm px-3 text-sm outline-none focus:bg-accent data-disabled:opacity-40"

export default function SessionActions({
  session,
  menu,
  setMenu,
  renaming,
  setRenaming,
  children,
}: {
  session: ListedSession
  /** Held by the row, so a press that began before these actions loaded opens them. */
  menu: boolean
  setMenu: (open: boolean) => void
  renaming: boolean
  setRenaming: (renaming: boolean) => void
  children: ReactNode
}) {
  const change = useApp((state) => state.changeSession)
  const fork = useApp((state) => state.forkSession)
  const open = useApp((state) => state.open)
  const pane = useApp((state) => state.center.activeGroup)
  const reorder = useApp((state) => state.reorderPin)
  const listed = useApp((state) => state.listed)
  const busy = useApp((state) => state.sessionActionBusy)
  const reachable = useApp((state) => machineReachable(state, nodeOf(session), session.id))
  const forkWithheld = useApp((state) => withheld(state, session.id, FORK_FEATURE))
  const blocked = busy || !reachable
  const { isMobile, setOpenMobile } = useSidebar()
  const press = useLongPress(() => setMenu(true))
  const coarse = useCoarsePointer()
  const pins = (listed ?? []).filter((row) => row.pinned).sort(pinOrder)
  const index = pins.findIndex((row) => row.id === session.id)
  const move = (direction: -1 | 1) => {
    const target = index + direction
    if (target < 0 || target >= pins.length) return
    void reorder(session.id, pins[direction < 0 ? target : target + 1]?.id ?? null).catch(
      actionFailed
    )
  }
  const title = useSessionLabel(session)
  const tree = useSessionWorktree(session)
  const [linking, setLinking] = useState(false)
  const href = `/sessions/${encodeURIComponent(session.id)}`
  return (
    <>
      <DropdownMenu.Root open={menu} onOpenChange={setMenu}>
        <SidebarMenuItem
          {...press}
          className={HOLD_FOR_MENU}
          onContextMenu={(event) => {
            event.preventDefault()
            setMenu(true)
          }}
          draggable={session.pinned && !renaming && !blocked && !coarse}
          onDragStart={(event) => {
            event.dataTransfer.setData(PIN_DRAG_TYPE, session.id)
            event.dataTransfer.effectAllowed = "move"
          }}
          onDragOver={(event) => {
            if (session.pinned && event.dataTransfer.types.includes(PIN_DRAG_TYPE))
              event.preventDefault()
          }}
          onDrop={(event) => {
            const id = event.dataTransfer.getData(PIN_DRAG_TYPE)
            if (id && session.pinned) {
              event.preventDefault()
              event.stopPropagation()
              void reorder(id, session.id).catch(actionFailed)
            }
          }}
          onKeyDown={(event) => {
            if (
              session.pinned &&
              event.altKey &&
              event.shiftKey &&
              ["ArrowUp", "ArrowDown"].includes(event.key)
            ) {
              event.preventDefault()
              move(event.key === "ArrowUp" ? -1 : 1)
            }
          }}
        >
          {renaming ? (
            <RenameSession session={session} close={() => setRenaming(false)} />
          ) : (
            <div className="flex min-w-0 items-center">
              {children}
              <ArchiveButton session={session} />
              <DropdownMenu.Trigger asChild>
                <ActionsTrigger title={title} />
              </DropdownMenu.Trigger>
            </div>
          )}
          <OpenSubagents id={session.id} />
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
                  <DropdownMenu.Item
                    className={MENU_ITEM}
                    disabled={blocked || index <= 0}
                    onSelect={() => move(-1)}
                  >
                    Move pin up
                  </DropdownMenu.Item>
                  <DropdownMenu.Item
                    className={MENU_ITEM}
                    disabled={blocked || index === pins.length - 1}
                    onSelect={() => move(1)}
                  >
                    Move pin down
                  </DropdownMenu.Item>
                </>
              )}
              <DropdownMenu.Item
                className={MENU_ITEM}
                disabled={blocked}
                onSelect={() => setRenaming(true)}
              >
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
        </SidebarMenuItem>
      </DropdownMenu.Root>
      {linking && tree && <Suspense fallback={null}><SessionCardPicker tree={tree} session={session.id} close={() => setLinking(false)} /></Suspense>}
    </>
  )
}
