import { ArrowUpIcon, ChevronDownIcon } from "lucide-react"

import { MENU_LABELS, NEXT_LABEL, SEND_KEYS, SEND_LABEL, SEND_SHORTCUTS, SEND_TIPS, type SendAction } from "@/composer/send-keys"
import { QUEUE_ACTION_ICONS } from "#web/composer/queue-tray"
import { Button } from "#web/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuShortcut,
  DropdownMenuTrigger,
} from "#web/components/ui/dropdown-menu"

/** The actions a prompt sent now can take besides waiting next. */
function laterActions(replace: boolean): Exclude<SendAction, "next">[] {
  return replace ? ["guide", "replace"] : ["guide"]
}

/** Send, and while a prompt sent now waits, a split button whose main part
 * sends it next and whose menu guides or replaces the run with it. */
export function SendButton({
  defers,
  replace,
  disabled,
  send,
}: {
  defers: boolean
  replace: boolean
  disabled: boolean
  send: (action: SendAction) => void
}) {
  if (!defers)
    return (
      <Button type="submit" className="h-8 shrink-0 pointer-coarse:h-11" disabled={disabled} data-testid="send" data-keeps-keyboard aria-keyshortcuts={SEND_SHORTCUTS.next}>
        <ArrowUpIcon />
        <span>{SEND_LABEL}</span>
      </Button>
    )
  return (
    <div className="flex shrink-0" role="group" aria-label="Send">
      <Button
        type="submit"
        className="h-8 rounded-r-none pointer-coarse:h-11"
        disabled={disabled}
        data-testid="send"
        data-keeps-keyboard
        title={SEND_TIPS.next}
        aria-label="Send next"
        aria-keyshortcuts={SEND_SHORTCUTS.next}
      >
        <ArrowUpIcon />
        <span>{NEXT_LABEL}</span>
      </Button>
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button
            type="button"
            className="h-8 w-8 rounded-l-none border-l border-l-primary-foreground/25 px-0 pointer-coarse:size-11"
            disabled={disabled}
            aria-label="More ways to send"
            data-testid="send-menu"
          >
            <ChevronDownIcon />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" side="top" className="max-w-72">
          {laterActions(replace).map((action) => {
            const Icon = QUEUE_ACTION_ICONS[action]
            return (
              <DropdownMenuItem
                key={action}
                className="items-start"
                aria-keyshortcuts={SEND_SHORTCUTS[action]}
                onSelect={() => send(action)}
              >
                <Icon aria-hidden className="mt-0.5" />
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className="flex w-full items-center gap-2">
                    {MENU_LABELS[action]}
                    <DropdownMenuShortcut className="pointer-coarse:hidden" aria-hidden>{SEND_KEYS[action]}</DropdownMenuShortcut>
                  </span>
                  <span className="text-xs text-muted-foreground">{SEND_TIPS[action]}</span>
                </span>
              </DropdownMenuItem>
            )
          })}
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  )
}

/** The keys under the composer while a prompt sent now waits, as the TUI's hint row shows them. */
export function SendHints({ replace }: { replace: boolean }) {
  return (
    <p className="composer-hints" data-testid="send-hints">
      {(["next", ...laterActions(replace)] as const).map((action) => (
        <span key={action} title={SEND_TIPS[action]}>
          <kbd>{SEND_KEYS[action]}</kbd> {action}
        </span>
      ))}
    </p>
  )
}
