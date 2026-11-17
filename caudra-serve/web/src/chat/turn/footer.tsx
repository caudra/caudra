import { EllipsisIcon } from "lucide-react"
import { memo, useContext, useState } from "react"

import { NEWER_SERVER } from "@/acp/composer"
import { TranscriptContext, useTranscript } from "@/chat/transcript"
import { CountDetails } from "@/chat/count-details"
import { MENU_PROMPT_CHARS, sameFacts, TURN_DETAILS, turnActionsLabel, turnDetails, turnFacts, turnReply, turnSummary, type TurnFacts } from "@/chat/turn/facts"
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
import { copy } from "@/lib/clipboard"
import { useFork } from "@/sessions/fork-button"
import "@/chat/turn/turn.css"

const TIME = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" })
/** Marks the footer once it holds the finished turn's facts. */
const TURN_USAGE = "turn-usage"
export const COPY_PROMPT = "Copy prompt"
export const COPY_RESPONSE = "Copy response"

/** How long the turn ran, which opens the rest of its facts on hover, click or tap. */
function Facts({ facts }: { facts: TurnFacts }) {
  const summary = turnSummary(facts)
  const details = turnDetails(facts)
  return (
    <span className="turn-facts">
      {details.length === 0 ? (
        summary
      ) : (
        <CountDetails title={TURN_DETAILS} facts={details} testId="turn-facts" label={summary === null ? TURN_DETAILS : `${summary} · ${TURN_DETAILS}`}>
          {summary ?? TURN_DETAILS}
        </CountDetails>
      )}
    </span>
  )
}

/** Copies the prompt or the turn's answer, read when the menu opens. */
function CopyItems({ promptKey }: { promptKey: string }) {
  const transcript = useContext(TranscriptContext).get()
  const prompt = transcript.entities[promptKey]
  const reply = turnReply(transcript, promptKey)
  return (
    <>
      {prompt?.type === "message" && <DropdownMenuItem onSelect={() => copy(prompt.text, "Prompt", true)}>{COPY_PROMPT}</DropdownMenuItem>}
      {reply !== "" && <DropdownMenuItem onSelect={() => copy(reply, "Response", true)}>{COPY_RESPONSE}</DropdownMenuItem>}
    </>
  )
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
          {(edit.shown || retry.shown || revert.shown || fork.shown) && <DropdownMenuSeparator />}
          <CopyItems promptKey={promptKey} />
        </DropdownMenuContent>
      </DropdownMenu>
      {edit.shown && <EditPromptDialog sessionId={sessionId} messageKey={promptKey} open={dialog === "edit"} onOpenChange={dialogOpen("edit")} />}
      {revert.shown && <RevertPromptDialog sessionId={sessionId} messageKey={promptKey} open={dialog === "revert"} onOpenChange={dialogOpen("revert")} />}
    </>
  )
}

/** The line under a turn: the prompt's menu throughout, and once the turn
 * ends, how long it ran, with who answered, at what thinking level, and the
 * tokens and price it took behind that. */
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
