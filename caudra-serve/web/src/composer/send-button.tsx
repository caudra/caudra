import { ArrowUpIcon, ChevronDownIcon, type LucideIcon } from "lucide-react"
import type { ReactNode } from "react"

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
import { REPLACE, REPLACE_TIP, SEND_GUIDANCE, SENDING_GUIDANCE } from "@/orchestration/model"

const MORE_WAYS_TO_SEND = "More ways to send"
const MORE_WAYS_TO_GUIDE = "More ways to guide"

/** The actions a prompt sent now can take besides waiting next. */
function laterActions(replace: boolean): Exclude<SendAction, "next">[] {
  return replace ? ["guide", "replace"] : ["guide"]
}

/** A send button whose main part sends one way and whose menu, `items`, the others. */
function SplitSend({ main, disabled, items, menuLabel, menuTestId }: { main: ReactNode; disabled: boolean; items: ReactNode; menuLabel: string; menuTestId: string }) {
  return (
    <div className="flex shrink-0" role="group" aria-label={SEND_LABEL}>
      {main}
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button
            type="button"
            className="h-8 w-8 rounded-l-none border-l border-l-primary-foreground/25 px-0 pointer-coarse:size-11"
            disabled={disabled}
            aria-label={menuLabel}
            data-testid={menuTestId}
          >
            <ChevronDownIcon />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" side="top" className="max-w-72">
          {items}
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  )
}

function SendMenuItem({ icon: Icon, label, action, tip, onSelect }: { icon: LucideIcon; label: string; action: SendAction; tip: string; onSelect: () => void }) {
  return (
    <DropdownMenuItem className="items-start" aria-keyshortcuts={SEND_SHORTCUTS[action]} onSelect={onSelect}>
      <Icon aria-hidden className="mt-0.5" />
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="flex w-full items-center gap-2">
          {label}
          <DropdownMenuShortcut className="pointer-coarse:hidden" aria-hidden>{SEND_KEYS[action]}</DropdownMenuShortcut>
        </span>
        <span className="text-xs text-muted-foreground">{tip}</span>
      </span>
    </DropdownMenuItem>
  )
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
    <SplitSend
      disabled={disabled}
      menuLabel={MORE_WAYS_TO_SEND}
      menuTestId="send-menu"
      main={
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
      }
      items={laterActions(replace).map((action) => (
        <SendMenuItem key={action} icon={QUEUE_ACTION_ICONS[action]} label={MENU_LABELS[action]} action={action} tip={SEND_TIPS[action]} onSelect={() => send(action)} />
      ))}
    />
  )
}

/** Send guidance to a subagent, and in its menu Replace…, which asks before it
 * stops the subagent's turn. */
export function GuideSendButton({ disabled, sending, replace }: { disabled: boolean; sending: boolean; replace: () => void }) {
  return (
    <SplitSend
      disabled={disabled}
      menuLabel={MORE_WAYS_TO_GUIDE}
      menuTestId="guide-send-menu"
      main={
        <Button type="submit" className="h-8 rounded-r-none pointer-coarse:h-11" disabled={disabled} data-testid="guide-send" data-keeps-keyboard aria-keyshortcuts={SEND_SHORTCUTS.next}>
          <ArrowUpIcon />
          <span>{sending ? SENDING_GUIDANCE : SEND_GUIDANCE}</span>
        </Button>
      }
      items={<SendMenuItem icon={QUEUE_ACTION_ICONS.replace} label={REPLACE} action="replace" tip={REPLACE_TIP} onSelect={replace} />}
    />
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
