import { MessageCircleQuestionIcon } from "lucide-react"
import { useState, type ReactNode } from "react"

import { BTW_TASKS_FEATURE } from "@/acp/controls"
import { ASK_DETAIL } from "@/chat/children/words"
import type { RowAction } from "#web/components/surfaces/list-card"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Textarea } from "#web/components/ui/textarea"
import { sessionFeatures, useApp } from "@/store"

export const ASK_ABOUT_TASK = "Ask about this task"
export const ASK_FIELD = "Side question about this task"

/** Whether the session takes side questions about its tasks. */
export function useAsksAboutTasks(sessionId: string): boolean {
  return useApp((state) => sessionFeatures(state, sessionId).includes(BTW_TASKS_FEATURE))
}

/** A side question about task `taskId` that does not interrupt it, which
 * opens the side panel to its answer. `asked` runs once it is sent. */
export function AskAboutTaskField({ sessionId, taskId, ready, asked }: { sessionId: string; taskId: string; ready: boolean; asked?: () => void }) {
  const askBtw = useApp((state) => state.askBtw)
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const [question, setQuestion] = useState("")
  const text = question.trim()
  return (
    <>
      <Textarea
        value={question}
        onChange={(event) => setQuestion(event.target.value)}
        aria-label={ASK_FIELD}
        placeholder="Ask without interrupting it"
        className="text-base md:text-sm"
      />
      <Button
        type="button"
        variant="outline"
        className="min-h-11 self-start"
        disabled={!ready || !text}
        onClick={() => {
          setQuestion("")
          setBtwOpen(sessionId)
          void askBtw(sessionId, text, taskId)
          asked?.()
        }}
      >
        Ask
      </Button>
    </>
  )
}

/** The menu item that asks a side question about task `taskId` while the
 * session is `ready` and takes them, and the dialog it opens. */
export function useAskAboutTask(sessionId: string, taskId: string, ready: boolean): { ask: RowAction | null; dialog: ReactNode } {
  const asks = useAsksAboutTasks(sessionId)
  const [asking, setAsking] = useState(false)
  const ask = asks && ready ? { label: ASK_ABOUT_TASK, icon: MessageCircleQuestionIcon, movesFocus: true, onSelect: () => setAsking(true) } : null
  const dialog = (
    <Dialog open={asking} onOpenChange={setAsking}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{ASK_ABOUT_TASK}</DialogTitle>
          <DialogDescription>{ASK_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-2">
          <AskAboutTaskField sessionId={sessionId} taskId={taskId} ready={ready} asked={() => setAsking(false)} />
        </DialogBody>
      </DialogContent>
    </Dialog>
  )
  return { ask, dialog }
}
