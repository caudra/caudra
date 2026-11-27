import { ChevronDownIcon, ChevronUpIcon, ClipboardListIcon } from "lucide-react"
import { useEffect, useId, useRef, useState } from "react"
import { toast } from "sonner"

import { BTW_FEATURE } from "@/acp/btw"
import { IMPLEMENT_PLAN_FEATURE, PLAN_READY_TEXTS } from "@/acp/controls"
import { Button } from "#web/components/ui/button"
import { Card, CardAction, CardFooter, CardHeader, CardTitle } from "#web/components/ui/card"
import "#web/chat/attention-seat.css"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"
import { sessionAttention } from "@/sessions/organization"
import { useApp } from "@/store"
import { ABOUT_PLAN } from "@/store/btw"
import { sessionFeatures } from "@/store/chat"

const COMPOSER = '[data-testid="prompt"]'
const CHAT = '[data-testid="chat"]'

/** Offers what to do with the plan the session finished in Plan, while it waits on nothing else.
 * Refine hides it on this page until the plan stops waiting, and leaves the person in the
 * message box. A side question about the plan leaves it waiting. */
export function PlanReady({ sessionId }: { sessionId: string }) {
  const waiting = useApp((state) => sessionAttention(state, sessionId) === "plan")
  const offered = useApp((state) => sessionFeatures(state, sessionId).includes(IMPLEMENT_PLAN_FEATURE))
  const asks = useApp((state) => sessionFeatures(state, sessionId).includes(BTW_FEATURE))
  const implementPlan = useApp((state) => state.implementPlan)
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const [refining, setRefining] = useState(false)
  const [implementing, setImplementing] = useState(false)
  const [folded, setFolded] = useState(false)
  const card = useRef<HTMLDivElement>(null)
  const choicesId = useId()
  useEffect(() => {
    if (waiting) return
    setRefining(false)
    setFolded(false)
  }, [waiting])
  if (!waiting || !offered || refining) return null

  async function implement(clearContext: boolean) {
    setImplementing(true)
    try {
      const warning = await implementPlan(sessionId, clearContext)
      if (warning !== null) toast.warning(warning)
    } catch (error) {
      toast.error(PLAN_READY_TEXTS.failed, { description: error instanceof Error ? error.message : String(error) })
    } finally {
      setImplementing(false)
    }
  }

  function refine() {
    const composer = card.current?.closest(CHAT)?.querySelector<HTMLElement>(COMPOSER)
    setRefining(true)
    moveKeyboardTo(composer)
  }

  const choices = [
    { label: PLAN_READY_TEXTS.implement, hint: PLAN_READY_TEXTS.implementHint, choose: () => void implement(false), testId: "plan-implement" },
    { label: PLAN_READY_TEXTS.clear, hint: PLAN_READY_TEXTS.clearHint, choose: () => void implement(true), testId: "plan-clear-implement" },
    { label: PLAN_READY_TEXTS.refine, hint: PLAN_READY_TEXTS.refineHint, choose: refine, testId: "plan-refine" },
    ...(asks ? [{ label: PLAN_READY_TEXTS.ask, hint: PLAN_READY_TEXTS.askHint, choose: () => setBtwOpen(sessionId, ABOUT_PLAN), testId: "plan-ask" }] : []),
  ]
  return (
    <Card ref={card} size="sm" className="attention-card" data-tone="plan" data-testid="plan-ready">
      <CardHeader>
        <CardTitle className="flex items-center gap-2">
          <ClipboardListIcon aria-hidden className="size-4" />
          {PLAN_READY_TEXTS.title}
        </CardTitle>
        <CardAction>
          <Button
            type="button"
            variant="ghost"
            size="icon-xs"
            className="pointer-coarse:size-11"
            aria-label={folded ? PLAN_READY_TEXTS.unfold : PLAN_READY_TEXTS.fold}
            aria-expanded={!folded}
            aria-controls={choicesId}
            onClick={() => setFolded(!folded)}
            data-testid="plan-fold"
          >
            {folded ? <ChevronUpIcon /> : <ChevronDownIcon />}
          </Button>
        </CardAction>
      </CardHeader>
      <CardFooter id={choicesId} hidden={folded} className="flex flex-col items-stretch gap-2">
        {choices.map(({ label, hint, choose, testId }, index) => (
          <Button
            key={label}
            type="button"
            variant={index === 0 ? "default" : "outline"}
            className="h-auto min-h-11 flex-col items-start gap-0.5 py-2 text-left whitespace-normal"
            disabled={implementing}
            onClick={choose}
            data-testid={testId}
          >
            <span>{label}</span>
            <span className="text-xs font-normal opacity-80">{hint}</span>
          </Button>
        ))}
      </CardFooter>
    </Card>
  )
}
