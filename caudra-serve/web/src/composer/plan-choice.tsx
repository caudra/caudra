import { useRef, type RefObject } from "react"

import { PLAN_CHOICE_TEXTS, type PlanChoice } from "@/acp/controls"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"
import { useApp } from "@/store"

/** Asks how a prompt the session refused goes in while it would plan behind
 * Build work: back to the message box, queued next, or in place of that work.
 * It belongs to the session that sent the prompt, and closing it any other way
 * keeps on editing. */
export function PlanChoiceDialog({ sessionId, input }: { sessionId: string; input: RefObject<HTMLTextAreaElement | null> }) {
  const held = useApp((state) => (state.planChoices[sessionId]?.length ?? 0) > 0)
  const choosePlan = useApp((state) => state.choosePlan)
  const keepEditing = useApp((state) => state.keepEditing)
  const chosen = useRef(false)

  function choose(choice: PlanChoice | null) {
    chosen.current = choice !== null
    if (choice === null) keepEditing(sessionId)
    else choosePlan(sessionId, choice)
  }

  return (
    <Dialog
      open={held}
      onOpenChange={(open) => {
        if (!open) choose(null)
      }}
    >
      <DialogContent
        data-testid="plan-choice"
        showCloseButton={false}
        onCloseAutoFocus={(event) => {
          event.preventDefault()
          moveKeyboardTo(input.current)
        }}
      >
        <DialogHeader>
          <DialogTitle>{PLAN_CHOICE_TEXTS.title}</DialogTitle>
        </DialogHeader>
        <DialogBody>
          <DialogDescription asChild>
            <div className="flex flex-col gap-1">
              {PLAN_CHOICE_TEXTS.body.map((line) => (
                <p key={line}>{line}</p>
              ))}
            </div>
          </DialogDescription>
        </DialogBody>
        <DialogFooter className="flex-col sm:flex-col">
          <Button variant="outline" className="min-h-11" onClick={() => choose(null)}>
            {PLAN_CHOICE_TEXTS.keepEditing}
          </Button>
          <Button className="min-h-11" onClick={() => choose("queue")}>
            {PLAN_CHOICE_TEXTS.queue}
          </Button>
          <Button variant="destructive" className="min-h-11" onClick={() => choose("stop")}>
            {PLAN_CHOICE_TEXTS.stop}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
