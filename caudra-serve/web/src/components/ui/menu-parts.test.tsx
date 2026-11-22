import { expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot } from "react-dom/client"

import { ContextMenu, ContextMenuContent, ContextMenuTrigger } from "#web/components/ui/context-menu"
import { DropdownMenu, DropdownMenuContent, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { MenuActions } from "#web/components/ui/menu-parts"

const LABEL = "Edit"
const KEY = "E"

for (const kind of ["context", "dropdown"] as const) {
  test(`${kind} actions show their shortcut and run the selected action`, async () => {
    const host = document.body.appendChild(document.createElement("div"))
    const root = createRoot(host)
    const onSelect = mock(() => {})
    const items = <MenuActions kind={kind} actions={[{ label: LABEL, shortcut: KEY, onSelect }]} />
    try {
      await act(async () => root.render(kind === "context" ? (
        <ContextMenu><ContextMenuTrigger asChild><button>Actions</button></ContextMenuTrigger><ContextMenuContent>{items}</ContextMenuContent></ContextMenu>
      ) : (
        <DropdownMenu open><DropdownMenuTrigger>Actions</DropdownMenuTrigger><DropdownMenuContent>{items}</DropdownMenuContent></DropdownMenu>
      )))
      if (kind === "context") {
        await act(async () => { host.querySelector("button")!.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true })) })
      }
      const item = document.querySelector<HTMLElement>('[role="menu"] [role="menuitem"]')!
      expect(item.textContent).toBe(LABEL + KEY)
      expect(item.querySelector(`[data-slot="${kind}-menu-shortcut"][aria-hidden="true"]`)?.textContent).toBe(KEY)
      await act(async () => item.click())
      expect(onSelect).toHaveBeenCalledTimes(1)
    } finally {
      await act(async () => root.unmount())
      host.remove()
    }
  })
}
