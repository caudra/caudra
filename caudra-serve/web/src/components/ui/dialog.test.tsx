import { afterEach, expect, mock, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { Dialog, DialogContent, DialogDescription, DialogTitle } from "#web/components/ui/dialog"
import { Sheet, SheetContent, SheetDescription, SheetTitle } from "#web/components/ui/sheet"
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "#web/components/ui/tooltip"

const NAME = "New session"
const ENTER = "enter"
const EXIT = "exit"
const roots: Root[] = []

globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

type Surface = "dialog" | "sheet"
/** The tooltip above the dialog: one still fading out after it closed, or one open. */
type Above = "closed" | "open"

function Opened({ surface, keepsEscape, onOpenChange }: { surface: Surface; keepsEscape: boolean; onOpenChange: (open: boolean) => void }) {
  const keep = keepsEscape ? (event: KeyboardEvent) => event.preventDefault() : undefined
  return surface === "dialog" ? (
    <Dialog open onOpenChange={onOpenChange}>
      <DialogContent onEscapeKeyDown={keep}>
        <DialogTitle>{NAME}</DialogTitle>
        <DialogDescription>{NAME}</DialogDescription>
      </DialogContent>
    </Dialog>
  ) : (
    <Sheet open onOpenChange={onOpenChange}>
      <SheetContent onEscapeKeyDown={keep}>
        <SheetTitle>{NAME}</SheetTitle>
        <SheetDescription>{NAME}</SheetDescription>
      </SheetContent>
    </Sheet>
  )
}

/** A tooltip opened after the dialog, so Radix counts it the newest layer,
 * as the tooltip of the button that opened the dialog is until React
 * updates the layer stack. Closed, it waits for an exit animation that never
 * ends here, so it stays mounted as one fading out does. */
function Tipped({ open }: { open: boolean }) {
  return (
    <Tooltip open={open}>
      <TooltipTrigger asChild>
        <button type="button">{NAME}</button>
      </TooltipTrigger>
      <TooltipContent style={{ animationName: open ? ENTER : EXIT }}>{NAME}</TooltipContent>
    </Tooltip>
  )
}

function mount(page: ReactNode): Root {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() => root.render(page))
  return root
}

test.each<[string, Surface, Above, boolean, [boolean][]]>([
  ["a dialog closes on an Escape a closed tooltip above it took", "dialog", "closed", false, [[false]]],
  ["a sheet closes on an Escape a closed tooltip above it took", "sheet", "closed", false, [[false]]],
  ["an open tooltip above a dialog takes Escape alone", "dialog", "open", false, []],
  ["a dialog that keeps Escape stays open when a closed tooltip above it took the key", "dialog", "closed", true, []],
  ["a sheet that keeps Escape stays open when a closed tooltip above it took the key", "sheet", "closed", true, []],
])("%s", (_, surface, above, keepsEscape, calls) => {
  const onOpenChange = mock((_open: boolean) => {})
  const opened = <Opened surface={surface} keepsEscape={keepsEscape} onOpenChange={onOpenChange} />
  const root = mount(<TooltipProvider>{opened}</TooltipProvider>)
  act(() => root.render(<TooltipProvider>{opened}<Tipped open /></TooltipProvider>))
  if (above === "closed") act(() => root.render(<TooltipProvider>{opened}<Tipped open={false} /></TooltipProvider>))
  expect(document.querySelectorAll('[data-slot="tooltip-content"]')).toHaveLength(1)

  act(() => void document.querySelector('[role="dialog"]')!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true })))

  expect(onOpenChange.mock.calls).toEqual(calls)
})
