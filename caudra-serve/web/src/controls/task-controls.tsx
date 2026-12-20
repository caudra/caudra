import { MessageCircleQuestionIcon } from "lucide-react"
import { useContext, useState, type ReactNode } from "react"

import { BTW_TASKS_FEATURE } from "@/acp/controls"
import { btwRunning, EMPTY_THREAD } from "@/btw/reducer"
import { ASK } from "@/btw/words"
import { ASK_DETAIL } from "@/chat/children/words"
import type { RowAction } from "#web/components/surfaces/list-card"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { ComposerFrame, ComposerInput, ComposerSubmit } from "#web/composer/frame"
import { sessionFeatures, StoreContext, useApp, type AppState } from "@/store"

export const ASK_ABOUT_TASK = "Ask about this task"
export const ASK_FIELD = "Side question about this task"

/** Whether the session takes side questions about its tasks. */
export function useAsksAboutTasks(sessionId: string): boolean {
  return useApp((state) => sessionFeatures(state, sessionId).includes(BTW_TASKS_FEATURE))
}

/** A side question about task `taskId` that does not interrupt it, which
 * opens the side panel to its answer. `asked` runs once it is sent. */
export function AskAboutTaskField({ sessionId, taskId, ready, asked }: { sessionId: string; taskId: string; ready: boolean; asked?: () => void }) {
  const store = useContext(StoreContext)!
  const [question, setQuestion] = useState("")
  const text = question.trim()
  const canAsk = (state: AppState) => ready && text !== "" && !btwRunning(state.btwThreads[sessionId] ?? EMPTY_THREAD)
  const enabled = useApp(canAsk)

  function ask() {
    const state = store.getState()
    if (!canAsk(state)) return
    setQuestion("")
    state.setBtwOpen(sessionId)
    void state.askBtw(sessionId, text, taskId)
    asked?.()
  }

  return (
    <ComposerFrame actions={<ComposerSubmit type="button" label={ASK} disabled={!enabled} onClick={ask} />}>
      <ComposerInput
        value={question}
        onChange={(event) => setQuestion(event.target.value)}
        onKeyDown={(event) => {
          if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return
          event.preventDefault()
          ask()
        }}
        aria-label={ASK_FIELD}
        enterKeyHint="send"
        placeholder="Ask without interrupting it"
      />
    </ComposerFrame>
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
          <AskAboutTaskField sessionId={sessionId} taskId={taskId} ready={asks && ready} asked={() => setAsking(false)} />
        </DialogBody>
      </DialogContent>
    </Dialog>
  )
  return { ask, dialog }
}
