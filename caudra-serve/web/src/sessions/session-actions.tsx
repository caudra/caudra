import { MoreHorizontalIcon } from "lucide-react"
import { DropdownMenu } from "radix-ui"
import { useState, type ReactNode } from "react"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { SidebarMenuItem, useSidebar } from "@/components/ui/sidebar"
import type { ListedSession } from "@/sessions/api"
import { pinOrder } from "@/sessions/organization"
import RenameSession from "@/sessions/rename-form"
import { actionFailed, PIN_DRAG_TYPE } from "@/sessions/session-row"
import { SessionSubagents } from "@/status/session-status"
import { nodeOf } from "@/lib/node"
import { FORK_FEATURE } from "@/acp/composer"
import { machineReachable, useApp, withheld } from "@/store"
import { copyText } from "@/lib/clipboard"

const MENU_ITEM =
  "flex min-h-11 cursor-default items-center rounded-sm px-3 text-sm outline-none focus:bg-accent data-disabled:opacity-40"

export default function SessionActions({
  session,
  initiallyOpen,
  children,
}: {
  session: ListedSession
  initiallyOpen: boolean
  children: ReactNode
}) {
  const change = useApp((state) => state.changeSession)
  const fork = useApp((state) => state.forkSession)
  const reorder = useApp((state) => state.reorderPin)
  const listed = useApp((state) => state.listed)
  const busy = useApp((state) => state.sessionActionBusy)
  const reachable = useApp((state) => machineReachable(state, nodeOf(session), session.id))
  const forkWithheld = useApp((state) => withheld(state, session.id, FORK_FEATURE))
  const blocked = busy || !reachable
  const { isMobile, setOpenMobile } = useSidebar()
  const [menu, setMenu] = useState(initiallyOpen)
  const [renaming, setRenaming] = useState(false)
  const pins = (listed ?? []).filter((row) => row.pinned).sort(pinOrder)
  const index = pins.findIndex((row) => row.id === session.id)
  const move = (direction: -1 | 1) => {
    const target = index + direction
    if (target < 0 || target >= pins.length) return
    void reorder(session.id, pins[direction < 0 ? target : target + 1]?.id ?? null).catch(
      actionFailed
    )
  }
  const title = session.title || session.name
  const href = `/sessions/${encodeURIComponent(session.id)}`
  return (
    <DropdownMenu.Root open={menu} onOpenChange={setMenu}>
      <SidebarMenuItem
        onContextMenu={(event) => {
          event.preventDefault()
          setMenu(true)
        }}
        draggable={session.pinned && !renaming && !blocked}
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
            <DropdownMenu.Trigger asChild>
              <Button
                variant="ghost"
                size="icon"
                className="size-11 shrink-0 sm:size-8"
                aria-label={`Actions for ${title}`}
              >
                <MoreHorizontalIcon />
              </Button>
            </DropdownMenu.Trigger>
          </div>
        )}
        <SessionSubagents id={session.id} />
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
                  session.archivedAt == null ? "Session archived" : "Session restored"
                ).catch(actionFailed)
              }
            >
              {session.archivedAt == null ? "Archive" : "Unarchive"}
            </DropdownMenu.Item>
            {!forkWithheld && (
              <DropdownMenu.Item
                className={MENU_ITEM}
                disabled={!reachable}
                onSelect={() => {
                  void fork(session.id)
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
                void copyText(new URL(href, location.origin).href)
                  .then(() => toast("Session link copied"))
                  .catch(actionFailed)
              }
            >
              Copy link
            </DropdownMenu.Item>
            <DropdownMenu.Item asChild className={MENU_ITEM}>
              <a href={href} target="_blank" rel="noopener noreferrer">
                Open in new tab
              </a>
            </DropdownMenu.Item>
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </SidebarMenuItem>
    </DropdownMenu.Root>
  )
}
