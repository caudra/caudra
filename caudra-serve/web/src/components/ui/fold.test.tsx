import { afterEach, beforeEach, expect, mock, spyOn, test, type Mock } from "bun:test"
import { act, useState, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from "#web/components/ui/alert-dialog"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { FOLDED } from "#web/components/ui/fold"
import { Sheet, SheetBody, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "#web/components/ui/sheet"

const TITLE = "Rename the session that holds the long investigation"
const INNER_TITLE = "Discard the draft?"
const DESCRIPTION = "Give it a name."
const FIELD = "Name"
const DRAFT = "half typed"
const CANCEL = "Cancel"
const SCROLLED = 120
const TOGGLE = "[data-fold-toggle]"
const CLOSE = "Close"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true

const roots: Root[] = []
let media: Mock<typeof matchMedia>

beforeEach(() => {
  media = spyOn(window, "matchMedia").mockImplementation(
    (query) => ({ matches: false, media: query, addEventListener: () => undefined, removeEventListener: () => undefined }) as unknown as MediaQueryList
  )
})

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  media.mockRestore()
  document.body.replaceChildren()
})

function mount(page: ReactNode): Root {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() => root.render(page))
  return root
}

const content = (title = TITLE) => [...document.querySelectorAll<HTMLElement>('[role="dialog"], [role="alertdialog"]')].find((dialog) => dialog.querySelector("h2")?.textContent === title)!
const toggleOf = (title = TITLE) => content(title).querySelector<HTMLButtonElement>(TOGGLE)!
const field = () => document.querySelector<HTMLInputElement>(`[aria-label="${FIELD}"]`)!
const press = (target: Element, key: string, init: KeyboardEventInit = {}) =>
  act(() => void target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init })))

function Draft() {
  const [value, setValue] = useState("")
  return <input aria-label={FIELD} value={value} onChange={(event) => setValue(event.target.value)} />
}

function Renaming({ open = true, onOpenChange = () => undefined, onKeyDown }: { open?: boolean; onOpenChange?: (open: boolean) => void; onKeyDown?: () => void }) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent onKeyDown={onKeyDown}>
        <DialogHeader>
          <DialogTitle>{TITLE}</DialogTitle>
          <DialogDescription>{DESCRIPTION}</DialogDescription>
        </DialogHeader>
        <DialogBody data-testid="body">
          <Draft />
        </DialogBody>
      </DialogContent>
    </Dialog>
  )
}

function type(value: string) {
  const input = field()
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

test("a dialog's whole title is its fold toggle and still names the dialog", () => {
  mount(<Renaming />)
  const dialog = content()
  const toggle = toggleOf()
  expect(toggle.type).toBe("button")
  expect(toggle.getAttribute("aria-expanded")).toBe("true")
  expect(toggle.textContent).toBe(TITLE)
  expect(toggle.closest("h2")?.id).toBe(dialog.getAttribute("aria-labelledby")!)
  expect(dialog.getAttribute("data-fold")).toBe("expanded")
})

test("an opening dialog focuses its first field, not the toggle above it", async () => {
  mount(<Renaming />)
  expect(document.activeElement === field()).toBe(true)
  await Promise.resolve()
  expect(toggleOf().hasAttribute("tabindex")).toBe(false)
})

test("an opening dialog without fields focuses its close button, not the toggle", () => {
  mount(
    <Dialog open>
      <DialogContent>
        <DialogTitle>{TITLE}</DialogTitle>
        <DialogDescription>{DESCRIPTION}</DialogDescription>
      </DialogContent>
    </Dialog>
  )
  expect(document.activeElement?.textContent).toBe(CLOSE)
})

test("folding keeps the draft and the focus on the toggle, and unfolding restores the scroll", () => {
  mount(<Renaming />)
  type(DRAFT)
  const body = document.querySelector<HTMLElement>('[data-testid="body"]')!
  body.scrollTop = SCROLLED
  act(() => toggleOf().click())
  expect(content().getAttribute("data-fold")).toBe(FOLDED)
  expect(document.querySelector('[data-slot="dialog-overlay"]')?.getAttribute("data-fold")).toBe(FOLDED)
  expect(toggleOf().getAttribute("aria-expanded")).toBe("false")
  expect(document.activeElement === toggleOf()).toBe(true)
  body.scrollTop = 0

  act(() => toggleOf().click())
  expect(content().getAttribute("data-fold")).toBe("expanded")
  expect(field().value).toBe(DRAFT)
  expect(body.scrollTop).toBe(SCROLLED)
})

test("a folded dialog runs none of its own shortcuts and lets nothing above it see the keys", () => {
  const own = mock(() => undefined)
  const above = mock(() => undefined)
  mount(<div onKeyDown={above}><Renaming onKeyDown={own} /></div>)
  press(toggleOf(), "Enter", { ctrlKey: true })
  expect([own.mock.calls.length, above.mock.calls.length]).toEqual([1, 1])

  act(() => toggleOf().click())
  press(toggleOf(), "Enter", { ctrlKey: true })
  expect([own.mock.calls.length, above.mock.calls.length]).toEqual([1, 1])
})

test("Escape still closes a folded dialog", () => {
  const onOpenChange = mock((_open: boolean) => undefined)
  mount(<Renaming onOpenChange={onOpenChange} />)
  act(() => toggleOf().click())
  press(toggleOf(), "Escape")
  expect(onOpenChange.mock.calls).toEqual([[false]])
})

test("a dialog opens expanded again after it closed folded", () => {
  const root = mount(<Renaming />)
  act(() => toggleOf().click())
  act(() => root.render(<Renaming open={false} />))
  act(() => root.render(<Renaming />))
  expect(toggleOf().getAttribute("aria-expanded")).toBe("true")
  expect(content().getAttribute("data-fold")).toBe("expanded")
})

test("a nested dialog folds on its own", () => {
  mount(
    <Dialog open>
      <DialogContent>
        <DialogTitle>{TITLE}</DialogTitle>
        <DialogDescription>{DESCRIPTION}</DialogDescription>
        <Dialog open>
          <DialogContent>
            <DialogTitle>{INNER_TITLE}</DialogTitle>
            <DialogDescription>{DESCRIPTION}</DialogDescription>
          </DialogContent>
        </Dialog>
      </DialogContent>
    </Dialog>
  )
  act(() => toggleOf(INNER_TITLE).click())
  expect([content().getAttribute("data-fold"), content(INNER_TITLE).getAttribute("data-fold")]).toEqual(["expanded", FOLDED])
})

test.each<[string, () => ReactNode]>([
  ["a title only screen readers get", () => (
    <Sheet open>
      <SheetContent>
        <SheetTitle className="sr-only">{TITLE}</SheetTitle>
        <SheetDescription>{DESCRIPTION}</SheetDescription>
      </SheetContent>
    </Sheet>
  )],
  ["a dialog that opts out, such as a full-screen viewer", () => (
    <Dialog open>
      <DialogContent foldable={false}>
        <DialogTitle>{TITLE}</DialogTitle>
        <DialogDescription>{DESCRIPTION}</DialogDescription>
      </DialogContent>
    </Dialog>
  )],
])("%s has no fold toggle", (_, page) => {
  mount(page())
  expect(document.querySelector(TOGGLE)).toBeNull()
  expect(document.querySelector("h2")?.textContent).toBe(TITLE)
})

test("a sheet folds to its title and starts on its first field", () => {
  mount(
    <Sheet open>
      <SheetContent side="bottom">
        <SheetHeader>
          <SheetTitle>{TITLE}</SheetTitle>
          <SheetDescription>{DESCRIPTION}</SheetDescription>
        </SheetHeader>
        <SheetBody>
          <Draft />
        </SheetBody>
      </SheetContent>
    </Sheet>
  )
  expect(document.activeElement === field()).toBe(true)
  type(DRAFT)
  act(() => toggleOf().click())
  expect(content().getAttribute("data-fold")).toBe(FOLDED)
  expect(document.querySelector('[data-slot="sheet-overlay"]')?.getAttribute("data-fold")).toBe(FOLDED)
  act(() => toggleOf().click())
  expect(field().value).toBe(DRAFT)
})

test("an alert dialog still focuses Cancel and folds without confirming", () => {
  const confirm = mock(() => undefined)
  mount(
    <AlertDialog open>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{TITLE}</AlertDialogTitle>
          <AlertDialogDescription>{DESCRIPTION}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{CANCEL}</AlertDialogCancel>
          <AlertDialogAction onClick={confirm}>Remove</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
  expect(document.activeElement?.textContent).toBe(CANCEL)
  act(() => toggleOf().click())
  press(toggleOf(), "Enter")
  expect(content().getAttribute("data-fold")).toBe(FOLDED)
  expect(confirm.mock.calls).toHaveLength(0)
})
