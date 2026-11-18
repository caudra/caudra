import { useLayoutEffect, useRef } from "react"
import { XIcon } from "lucide-react"
import { Button } from "#web/components/ui/button"
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "#web/components/ui/sheet"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { useApp } from "@/store"
import type { IntelPanel } from "@/store/intel"
import ProblemsDrawer from "./problems-drawer"
import ReferencesPeek from "./references-peek"

export default function IntelSurfaces({ panel, phone }: { panel: IntelPanel; phone: boolean }) {
  const setPanel = useApp(state => state.setIntelPanel)
  const trigger = useRef(document.activeElement)
  const returnFocus = useFocusReturn(phone)
  const region = useRef<HTMLDivElement>(null)
  const close = () => setPanel(null)
  const title = panel.kind === "problems" ? "Problems" : "References"
  useLayoutEffect(() => {
    if (phone) return
    const element = region.current
    element?.focus()
    return () => {
      const focused = document.activeElement
      if (focused !== document.body && !element?.contains(focused)) return
      if (trigger.current instanceof HTMLElement && trigger.current.isConnected) trigger.current.focus()
    }
  }, [phone])
  const body = panel.kind === "problems" ? <ProblemsDrawer worktree={panel.worktree} revealed={() => { if (phone) setPanel(null) }} /> : <ReferencesPeek request={panel} revealed={() => { if (phone) setPanel(null) }} />
  if (phone) return <Sheet open onOpenChange={open => { if (!open) close() }}><SheetContent side="bottom" className="h-[calc(0.8*var(--viewport-height,100dvh))]! gap-0 pb-[env(safe-area-inset-bottom)]" onCloseAutoFocus={returnFocus}>
    <SheetHeader><SheetTitle>{title}</SheetTitle><SheetDescription>Syntax checks and approximate navigation</SheetDescription></SheetHeader>{body}
  </SheetContent></Sheet>
  return <div ref={region} role="region" aria-label={title} tabIndex={-1} className="flex h-full min-h-0 flex-col outline-none!" onKeyDown={event => { if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); close() } }}>
    <div className="flex h-8 shrink-0 items-center justify-between border-b pr-1 pl-3">
      <h2 className="text-[11px] font-semibold tracking-wide text-muted-foreground uppercase">{title}</h2>
      <Button variant="ghost" size="icon-xs" className="rounded-sm" onClick={close} aria-label={`Close ${title}`} title={`Close ${title} (Escape)`}><XIcon /></Button>
    </div>{body}
  </div>
}
