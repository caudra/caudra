import { useId, type ReactNode } from "react"
import { EllipsisVerticalIcon, type LucideIcon } from "lucide-react"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger
} from "#web/components/ui/dropdown-menu"
import { MachineName } from "#web/nodes/machine"
import { sayUnavailable } from "./control"
import type { BrowserTab } from "./page"
import type { ViewerKind } from "@/browser/schema"
import { AddToSessionMenu } from "#web/sessions/send-to-session"
import type { SendTo } from "#web/sessions/use-send-to"

export const BROWSER_MENU = "Browser menu"
export const SENDS_HERE = "Grab, Screenshot and Cite add to"
const VIEWS: [ViewerKind, string][] = [
  ["dom", "DOM view"],
  ["screencast", "Screencast"]
]

/** A menu entry that cannot always act. */
export type MenuAction = { label: string; icon: LucideIcon; unavailable: string | null; run: () => void }

type Props = {
  tab: BrowserTab
  sendTo: SendTo
  /** Opens the picker, outside the menu. */
  choose: () => void
  view: ViewerKind
  chooseView: (kind: ViewerKind) => void
  actions: MenuAction[]
  children?: ReactNode
}

/** The browser tab's ⋮ menu: where Grab and Screenshot send, the view, and the less used tools. */
export function BrowserMenu({ tab, sendTo, choose, view, chooseView, actions, children }: Props) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger className="browser-button" aria-label={BROWSER_MENU} title={BROWSER_MENU}>
        <EllipsisVerticalIcon />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-64">
        <DropdownMenuLabel className="flex min-w-0 items-center gap-1">
          <span className="truncate">{sendTo.place?.name ?? tab.project}</span>
          <MachineName node={tab.node} />
          <span className="ml-auto shrink-0">Experimental</span>
        </DropdownMenuLabel>
        <AddToSessionMenu sendTo={sendTo} choose={choose} heading={SENDS_HERE} />
        {children}
        <DropdownMenuSeparator />
        <DropdownMenuLabel>View</DropdownMenuLabel>
        <DropdownMenuRadioGroup
          value={view}
          onValueChange={(value) => chooseView(value === "screencast" ? "screencast" : "dom")}
        >
          {VIEWS.map(([kind, label]) => (
            <DropdownMenuRadioItem key={kind} value={kind}>
              {label}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
        <DropdownMenuSeparator />
        {actions.map((action) => (
          <ActionItem key={action.label} {...action} />
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** A menu item that stays focusable while it cannot act and says why when chosen, like `Control`. */
export function ActionItem({ label, icon: Icon, unavailable, run }: MenuAction) {
  const reason = useId()
  return (
    <>
      <DropdownMenuItem
        className="aria-disabled:opacity-50"
        aria-disabled={unavailable ? true : undefined}
        aria-describedby={unavailable ? reason : undefined}
        title={unavailable ?? undefined}
        onSelect={() => (unavailable ? sayUnavailable(unavailable) : run())}
      >
        <Icon />
        {label}
      </DropdownMenuItem>
      {unavailable && (
        <span id={reason} hidden>
          {unavailable}
        </span>
      )}
    </>
  )
}
