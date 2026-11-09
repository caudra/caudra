import { DropdownMenu } from "radix-ui"
import { toast } from "sonner"
import { copyText } from "@/lib/clipboard"
import type { FrameMenu } from "./dom-messages"
import type { DomTarget } from "./schema"

export const MENU_ITEM =
  "flex min-h-11 cursor-default items-center rounded-sm px-3 text-sm outline-none focus:bg-accent data-disabled:opacity-40 sm:min-h-8"
export const COPIED_LINK = "Copied the link"
export const COPIED_TEXT = "Copied the text"
export const COPY_FAILED = "Could not copy. The browser did not allow access to the clipboard."

function copy(text: string, done: string) {
  copyText(text).then(
    () => toast.success(done),
    () => toast.error(COPY_FAILED)
  )
}

/** The DOM view's context menu, opened where the user right-clicked in the frame. */
export function DomMenu({
  menu,
  quote,
  grab,
  close
}: {
  menu: FrameMenu
  quote: ((text: string) => void) | null
  grab: (target: DomTarget) => void
  close: () => void
}) {
  const { target, selection, link, text } = menu
  const items = [
    quote && target && { label: "Add element to chat", run: () => grab(target) },
    quote && selection && { label: "Add selection to chat", run: () => quote(selection) },
    link && { label: "Copy link address", run: () => copy(link, COPIED_LINK) },
    text && { label: "Copy text", run: () => copy(text, COPIED_TEXT) }
  ].filter((item) => !!item)
  if (!items.length) return null
  return (
    <DropdownMenu.Root open onOpenChange={(open) => !open && close()}>
      <DropdownMenu.Trigger asChild>
        <span className="browser-dom-menu-anchor" style={{ left: menu.x, top: menu.y }} />
      </DropdownMenu.Trigger>
      <DropdownMenu.Portal>
        <DropdownMenu.Content
          align="start"
          className="z-50 min-w-48 rounded-lg border bg-popover p-1 text-popover-foreground shadow-lg"
        >
          {items.map((item) => (
            <DropdownMenu.Item key={item.label} className={MENU_ITEM} onSelect={item.run}>
              {item.label}
            </DropdownMenu.Item>
          ))}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  )
}
