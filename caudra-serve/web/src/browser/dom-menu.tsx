import { CopyIcon, LinkIcon, MousePointerIcon, TextQuoteIcon } from "lucide-react"
import { DropdownMenu } from "radix-ui"
import { copy } from "#web/lib/clipboard"
import type { FrameMenu } from "./dom-messages"
import type { DomTarget } from "@/browser/schema"

export const MENU_ITEM =
  "flex min-h-11 items-center gap-2 rounded-sm px-3 text-sm outline-none focus:bg-accent data-disabled:opacity-40 sm:min-h-8 [&_svg]:size-4 [&_svg]:shrink-0"

/** The DOM view's context menu, opened where the user right-clicked in the frame. */
export function DomMenu({
  menu,
  quote,
  target,
  grab,
  close
}: {
  menu: FrameMenu
  quote: ((text: string) => void) | null
  /** The title of the session the page adds to. */
  target: string | null
  grab: (target: DomTarget) => void
  close: () => void
}) {
  const { target: element, selection, link, text } = menu
  const items = [
    quote && target && element && { label: `Add element to ${target}`, icon: MousePointerIcon, run: () => grab(element) },
    quote && target && selection && { label: `Add selection to ${target}`, icon: TextQuoteIcon, run: () => quote(selection) },
    link && { label: "Copy link address", icon: LinkIcon, run: () => copy(link, "Link") },
    text && { label: "Copy text", icon: CopyIcon, run: () => copy(text, "Text", true) }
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
              <item.icon aria-hidden />
              {item.label}
            </DropdownMenu.Item>
          ))}
        </DropdownMenu.Content>
      </DropdownMenu.Portal>
    </DropdownMenu.Root>
  )
}
