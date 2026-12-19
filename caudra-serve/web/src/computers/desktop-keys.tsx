import { type PointerEvent, type Ref } from "react"
import { ArrowDownIcon, ArrowLeftIcon, ArrowRightIcon, ArrowUpIcon, CornerDownLeftIcon, KeyboardIcon } from "lucide-react"

import { FUNCTION_KEYS, KEY_ROW, KEYS } from "@/computers/text"
import { Control } from "#web/browser/control"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuShortcut,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "#web/components/ui/dropdown-menu"

/** A menu that opens and closes without moving, as the desktop's controls never animate. */
export const STILL_MENU = "data-open:animate-none data-closed:animate-none"
const FUNCTION_KEY_COUNT = 12

type Combo = { label: string; shortcut?: string; keys: string[] }

/** The keys a browser keeps for itself or a person cannot type into a desktop, as combos the desktop presses in order. */
export const KEY_COMBOS: Combo[] = [
  { label: "Terminal", shortcut: "Ctrl+Alt+T", keys: ["Control", "Alt", "t"] },
  { label: "Super", keys: ["Meta"] },
  { label: "Alt+Tab", keys: ["Alt", "Tab"] },
  { label: "Alt+F4", keys: ["Alt", "F4"] },
  { label: "Ctrl+W", keys: ["Control", "w"] },
  { label: "Esc", keys: ["Escape"] },
]
/** Keeps the on-screen keyboard up while a key in the row is tapped. */
const keepFocus = (event: PointerEvent) => event.preventDefault()
const FUNCTION_COMBOS = Array.from({ length: FUNCTION_KEY_COUNT }, (_, index) => `F${index + 1}`)

/** The modifiers the phone's key row holds for the next key, by the key the desktop takes. */
export const STICKY_KEYS = [
  { label: "Ctrl", key: "Control" },
  { label: "Alt", key: "Alt" },
  { label: "Super", key: "Meta" },
] as const
const ROW_KEYS = [
  { label: "Esc", key: "Escape" },
  { label: "Tab", key: "Tab" },
] as const
const ICON_KEYS = [
  { label: "Left", key: "ArrowLeft", icon: ArrowLeftIcon },
  { label: "Up", key: "ArrowUp", icon: ArrowUpIcon },
  { label: "Down", key: "ArrowDown", icon: ArrowDownIcon },
  { label: "Right", key: "ArrowRight", icon: ArrowRightIcon },
  { label: "Enter", key: "Enter", icon: CornerDownLeftIcon },
] as const

/** Keys ▾: presses a combo on the desktop. Opening it lets the keyboard go, and closing it focuses the trigger. While
 * the desktop holds the keyboard, the trigger shows it and its title says `captured`. */
export function KeysMenu({
  press,
  unavailable,
  onOpenChange,
  trigger,
  captured,
}: {
  press: (keys: string[]) => void
  unavailable: string | null
  onOpenChange: (open: boolean) => void
  trigger: Ref<HTMLButtonElement>
  captured: string | null
}) {
  const label = (
    <>
      <KeyboardIcon />
      <span className="browser-label">{KEYS}</span>
    </>
  )
  if (unavailable)
    return (
      <Control aria-label={KEYS} unavailable={unavailable} data-testid="desktop-keys">
        {label}
      </Control>
    )
  return (
    <DropdownMenu onOpenChange={onOpenChange}>
      <DropdownMenuTrigger
        ref={trigger}
        className="browser-button"
        aria-label={KEYS}
        title={captured ?? KEYS}
        data-captured={captured ? true : undefined}
        data-testid="desktop-keys"
      >
        {label}
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className={STILL_MENU}>
        {KEY_COMBOS.map((combo) => (
          <DropdownMenuItem key={combo.label} onSelect={() => press(combo.keys)}>
            {combo.label}
            {combo.shortcut && <DropdownMenuShortcut>{combo.shortcut}</DropdownMenuShortcut>}
          </DropdownMenuItem>
        ))}
        <DropdownMenuSub>
          <DropdownMenuSubTrigger>{FUNCTION_KEYS}</DropdownMenuSubTrigger>
          <DropdownMenuSubContent className={STILL_MENU}>
            {FUNCTION_COMBOS.map((key) => (
              <DropdownMenuItem key={key} onSelect={() => press([key])}>
                {key}
              </DropdownMenuItem>
            ))}
          </DropdownMenuSubContent>
        </DropdownMenuSub>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** The keys a phone's on-screen keyboard lacks. Ctrl, Alt and Super stay down for the next key, here or typed. */
export function PhoneKeyRow({
  press,
  sticky,
  setSticky,
  unavailable,
}: {
  press: (keys: string[]) => void
  sticky: readonly string[]
  setSticky: (keys: string[]) => void
  unavailable: string | null
}) {
  const tap = (key: string) => {
    press([...sticky, key])
    setSticky([])
  }
  return (
    <div className="desktop-key-row" role="toolbar" aria-label={KEY_ROW} data-testid="desktop-key-row">
      {ROW_KEYS.map(({ label, key }) => (
        <Control key={key} unavailable={unavailable} onPointerDown={keepFocus} onClick={() => tap(key)}>
          {label}
        </Control>
      ))}
      {STICKY_KEYS.map(({ label, key }) => (
        <Control
          key={key}
          unavailable={unavailable} onPointerDown={keepFocus}
          aria-pressed={sticky.includes(key)}
          onClick={() => setSticky(sticky.includes(key) ? sticky.filter((held) => held !== key) : [...sticky, key])}
        >
          {label}
        </Control>
      ))}
      {ICON_KEYS.map(({ label, key, icon: Icon }) => (
        <Control key={key} unavailable={unavailable} onPointerDown={keepFocus} aria-label={label} title={label} onClick={() => tap(key)}>
          <Icon />
        </Control>
      ))}
    </div>
  )
}
