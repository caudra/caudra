import { EllipsisIcon } from "lucide-react"
import { memo, useState } from "react"

import { NEWER_SERVER } from "@/acp/composer"
import { formatElapsed } from "@/chat/clock"
import { useTranscript } from "@/chat/transcript"
import { CountDetails } from "@/chat/count-details"
import { BILLED_TOKENS, billedFacts, formatCost, formatTokens, MENU_PROMPT_CHARS, sameFacts, turnActionsLabel, turnFacts, type TurnFacts } from "@/chat/turn/facts"
import { Button } from "@/components/ui/button"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import {
  EditPromptDialog,
  RevertPromptDialog,
  usePromptEdit,
  usePromptRetry,
  usePromptRevert,
} from "@/composer/prompt-actions"
import { useFork } from "@/sessions/fork-button"
import "@/chat/turn/turn.css"

const TIME = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" })
/** Marks the footer once it holds the finished turn's facts. */
const TURN_USAGE = "turn-usage"

function Facts({ facts }: { facts: TurnFacts }) {
  const parts = [
    facts.model && <span key="model">{facts.model}</span>,
    facts.thinking && <span key="thinking">thinking {facts.thinking}</span>,
    facts.tokens && (
      <span key="tokens">
        <CountDetails title={BILLED_TOKENS} facts={billedFacts(facts.tokens, facts.costUsd)} testId="turn-tokens">
          {formatTokens(facts.tokens.inputTokens)} in, {formatTokens(facts.tokens.outputTokens)} out
        </CountDetails>
      </span>
    ),
    facts.costUsd !== undefined && <span key="cost">{formatCost(facts.costUsd)}</span>,
    facts.durationMs !== undefined && <span key="duration">{formatElapsed(facts.durationMs)}</span>,
  ].filter(Boolean)
  return <span className="turn-facts">{parts}</span>
}

/** The prompt's actions, and when it was sent. Edit and revert ask first in
 * a dialog of their own, which outlives the menu that opened it. */
function TurnMenu({ sessionId, promptKey, sentAt }: { sessionId: string; promptKey: string; sentAt?: number }) {
  const prompt = useTranscript((transcript) => {
    const item = transcript.entities[promptKey]
    return item?.type === "message" ? item.text.slice(0, MENU_PROMPT_CHARS * 2) : ""
  })
  const edit = usePromptEdit(sessionId, promptKey)
  const retry = usePromptRetry(sessionId, promptKey)
  const revert = usePromptRevert(sessionId, promptKey)
  const fork = useFork(sessionId, promptKey)
  const [dialog, setDialog] = useState<"edit" | "revert" | null>(null)
  const dialogOpen = (which: "edit" | "revert") => (open: boolean) => setDialog(open ? which : null)
  return (
    <>
      <DropdownMenu modal={false}>
        <DropdownMenuTrigger asChild>
          <Button type="button" variant="ghost" size="icon-xs" className="turn-menu pointer-coarse:size-11" aria-label={turnActionsLabel(prompt)}>
            <EllipsisIcon />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="min-w-44">
          {sentAt !== undefined && <DropdownMenuLabel className="text-xs font-normal text-muted-foreground">Sent {TIME.format(sentAt)}</DropdownMenuLabel>}
          {sentAt !== undefined && <DropdownMenuSeparator />}
          {edit.shown && (
            <DropdownMenuItem disabled={!edit.ready} title="Edit this prompt. Files are not reverted." onSelect={() => setDialog("edit")}>
              Edit
            </DropdownMenuItem>
          )}
          {retry.shown && (
            <DropdownMenuItem disabled={!retry.ready} title={retry.supported ? "Retry the last prompt. Files are not reverted." : NEWER_SERVER} onSelect={() => void retry.retry()}>
              {retry.supported ? "Retry" : `Retry · ${NEWER_SERVER}`}
            </DropdownMenuItem>
          )}
          {revert.shown && (
            <DropdownMenuItem disabled={!revert.ready} onSelect={() => setDialog("revert")}>
              Revert
            </DropdownMenuItem>
          )}
          {fork.shown && (
            <DropdownMenuItem disabled={!fork.ready} title={fork.title} onSelect={fork.fork}>
              {fork.label}
            </DropdownMenuItem>
          )}
        </DropdownMenuContent>
      </DropdownMenu>
      {edit.shown && <EditPromptDialog sessionId={sessionId} messageKey={promptKey} open={dialog === "edit"} onOpenChange={dialogOpen("edit")} />}
      {revert.shown && <RevertPromptDialog sessionId={sessionId} messageKey={promptKey} open={dialog === "revert"} onOpenChange={dialogOpen("revert")} />}
    </>
  )
}

/** The line under a turn: the prompt's menu throughout, and once the turn
 * ends, who answered, at what thinking level, the tokens and price it took,
 * and how long it ran. */
export const TurnFooter = memo(function TurnFooter({ sessionId, messageId }: { sessionId: string; messageId: string }) {
  const promptKey = `user:${messageId}`
  const facts = useTranscript((transcript) => turnFacts(transcript, promptKey), sameFacts)
  if (facts === null) return null
  return (
    <footer className="turn-footer" data-testid={facts.running ? undefined : TURN_USAGE} data-running={facts.running}>
      {!facts.running && <Facts facts={facts} />}
      <TurnMenu sessionId={sessionId} promptKey={promptKey} sentAt={facts.sentAt} />
    </footer>
  )
})
