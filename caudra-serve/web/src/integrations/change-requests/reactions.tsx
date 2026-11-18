import { useEffect, useRef, useState } from "react"
import { SmilePlusIcon } from "lucide-react"
import { toast } from "sonner"
import { Button } from "#web/components/ui/button"
import { Popover, PopoverContent, PopoverTrigger } from "#web/components/ui/popover"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { useApp } from "@/store"
import type { Reaction, ReactionGroup, RequestRef } from "@/integrations/schema"
import { overlayValue, REACTIONS, reactionTooltip, toggleReaction, type Overlay } from "./extras-model"

export const REACTION_FAILED = "Could not save the reaction"

export function Reactions({ request, subject, groups, allowed, login, refresh }: { request: RequestRef; subject: string | null; groups: ReactionGroup[]; allowed: boolean; login?: string; refresh: () => void }) {
  const client = useApp(state => state.integrationsClient)
  const [overlay, setOverlay] = useState<Overlay<ReactionGroup[]> | null>(null)
  const [busy, setBusy] = useState(false)
  const pending = useRef(false)
  const [open, setOpen] = useState(false)
  const shown = overlayValue(groups, overlay)
  useEffect(() => { if (overlay && overlay.signature !== JSON.stringify(groups)) setOverlay(null) }, [groups, overlay])
  const toggle = async (reaction: Reaction) => {
    if (!allowed || pending.current) return
    pending.current = true
    setBusy(true)
    setOpen(false)
    const on = !shown.find(group => group.reaction === reaction)?.viewer_reacted
    const previous = overlay
    setOverlay({ signature: JSON.stringify(groups), value: toggleReaction(shown, reaction, login) })
    try { await client.react(request, { subject, reaction, on }); refresh() }
    catch { setOverlay(previous); toast.error(REACTION_FAILED) }
    finally { pending.current = false; setBusy(false) }
  }
  if (!allowed && !shown.some(group => group.count > 0)) return null
  return <div className="flex flex-wrap gap-1">
    {REACTIONS.map(({ reaction, emoji, name }) => {
      const group = shown.find(group => group.reaction === reaction && group.count > 0)
      return group && <Tooltip key={reaction}><TooltipTrigger asChild><span>
        <Button variant={group.viewer_reacted ? "secondary" : "outline"} size="sm" className="rounded-full pointer-coarse:min-h-11 pointer-coarse:min-w-11" aria-label={`${name}, ${group.count}`} aria-pressed={group.viewer_reacted} disabled={!allowed || busy} onClick={() => { void toggle(reaction) }}>{emoji} {group.count}</Button>
      </span></TooltipTrigger><TooltipContent>{reactionTooltip(group, name, login)}</TooltipContent></Tooltip>
    })}
    {allowed && <Popover open={open} onOpenChange={setOpen}><PopoverTrigger asChild><Button variant="ghost" size="icon" aria-label="Add a reaction" className="pointer-coarse:min-h-11 pointer-coarse:min-w-11" disabled={busy}><SmilePlusIcon className="size-4" /></Button></PopoverTrigger>
      <PopoverContent className="flex w-auto flex-wrap gap-1" aria-label="Reactions">{REACTIONS.map(({ reaction, emoji, name }) => <Button key={reaction} variant="ghost" size="icon" aria-label={name} className="pointer-coarse:min-h-11 pointer-coarse:min-w-11" onClick={() => { void toggle(reaction) }}>{emoji}</Button>)}</PopoverContent>
    </Popover>}
  </div>
}
