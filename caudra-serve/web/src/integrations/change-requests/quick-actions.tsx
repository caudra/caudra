import { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent } from "react"
import { toast } from "sonner"
import { Button } from "#web/components/ui/button"
import { useApp } from "@/store"
import type { Capabilities, ChangeRequest, RequestRef } from "@/integrations/schema"
import { defaultMethod, lastMethod, rememberMethod } from "./actions-model"
import { ConfirmButton } from "./confirm-button"
import { closeSummary, quickActions, requestKey, sweepModel, type Sweep } from "./sweep-model"
import { useInlineConfirm } from "./use-inline-confirm"

export type QuickRequest = { ref: RequestRef; request: ChangeRequest; capabilities: Capabilities }
type Changed = (ref: RequestRef, change: Partial<Pick<ChangeRequest, "state" | "draft">>) => void
const onlyShift = (event: KeyboardEvent) => event.shiftKey && !event.altKey && !event.ctrlKey && !event.metaKey
const editing = (target: EventTarget | null) => target instanceof Element && !!target.closest('input, textarea, select, [contenteditable="true"]')

export function useCloseSweep(items: QuickRequest[], refresh: () => void, changed?: Changed) {
  const client = useApp(state => state.integrationsClient)
  const [visible, setVisible] = useState(false)
  const [selected, setSelected] = useState<Sweep>(null)
  const [busy, setBusy] = useState(false)
  const pending = useRef(false)
  const active = useRef<Sweep>(null)
  const pointerId = useRef<number | null>(null)
  const latest = useRef({ items, refresh, changed })
  latest.current = { items, refresh, changed }
  const select = (next: Sweep) => { active.current = next; if (next === null) pointerId.current = null; setSelected(next) }
  const close = async (keys: readonly string[]) => {
    if (pending.current || !keys.length) return
    const rows = keys.flatMap(key => latest.current.items.filter(item => requestKey(item.ref) === key))
    if (!rows.length) return
    pending.current = true
    setBusy(true)
    let closed = 0
    const errors: { number: number; reason: string }[] = []
    for (const row of rows) {
      const noun = row.capabilities.change_request_noun ?? "change request"
      try {
        const detail = await client.detail(row.ref)
        if (!row.capabilities.change_requests || !detail.permissions.close) throw new Error(`You do not have permission to close this ${noun}`)
        if (detail.state === "merged") throw new Error(`This ${noun} has already been merged`)
        if (detail.state !== "closed") await client.state(row.ref, "closed")
        latest.current.changed?.(row.ref, { state: "closed" })
        closed++
      } catch (error) { errors.push({ number: row.ref.number, reason: error instanceof Error ? error.message : String(error) }) }
    }
    const first = rows[0]!.capabilities
    const message = closeSummary(rows.length, closed, first.change_request_noun ?? "change request", first.change_request_sigil ?? "#", errors)
    if (errors.length) toast.error(message.title, { description: <div className="whitespace-pre-line">{message.description}</div> })
    else toast.success(message.title)
    pending.current = false
    setBusy(false)
    latest.current.refresh()
  }
  const closeRef = useRef(close)
  closeRef.current = close
  const enter = (key: string) => {
    const item = latest.current.items.find(item => requestKey(item.ref) === key)
    select(sweepModel(active.current, { type: "enter", key, eligible: !!item?.capabilities.change_requests && item.request.state === "open" }))
  }
  useEffect(() => {
    const keys = (event: KeyboardEvent) => {
      if (event.key === "Escape") { select(null); setVisible(false); return }
      if (event.altKey || event.ctrlKey || event.metaKey) select(null)
      setVisible(onlyShift(event) && !editing(event.target))
    }
    const cancel = () => { select(null); setVisible(false) }
    const release = (event: PointerEvent) => {
      if (event.pointerId !== pointerId.current) return
      const keys = active.current
      select(null)
      if (keys) void closeRef.current(keys)
    }
    const move = (event: PointerEvent) => {
      if (active.current === null) return
      const key = document.elementFromPoint(event.clientX, event.clientY)?.closest<HTMLElement>("[data-close-key]")?.dataset.closeKey
      if (key) enter(key)
    }
    document.addEventListener("keydown", keys)
    document.addEventListener("keyup", keys)
    document.addEventListener("pointermove", move)
    document.addEventListener("pointerup", release)
    document.addEventListener("pointercancel", cancel)
    window.addEventListener("blur", cancel)
    return () => {
      document.removeEventListener("keydown", keys); document.removeEventListener("keyup", keys)
      document.removeEventListener("pointermove", move); document.removeEventListener("pointerup", release); document.removeEventListener("pointercancel", cancel)
      window.removeEventListener("blur", cancel)
    }
  }, [])
  const start = (item: QuickRequest, event: ReactPointerEvent) => {
    if (event.button !== 0 || !event.shiftKey || event.ctrlKey || event.metaKey || event.altKey || !visible || pending.current || active.current !== null || !item.capabilities.change_requests || item.request.state !== "open") return
    event.preventDefault()
    event.stopPropagation()
    select(sweepModel(null, { type: "start", key: requestKey(item.ref), eligible: true }))
    pointerId.current = event.pointerId
  }
  return { visible: visible || selected !== null, selected, busy, start, enter, close }
}

export function RowQuickActions({ item, sweep, refresh, changed }: { item: QuickRequest; sweep: ReturnType<typeof useCloseSweep>; refresh: () => void; changed?: Changed }) {
  const client = useApp(state => state.integrationsClient)
  const [busy, setBusy] = useState(false)
  const pending = useRef(false)
  const actions = quickActions(item.request)
  const run = async (action: "merge" | "ready" | "reopen") => {
    if (pending.current || sweep.busy) return
    pending.current = true
    setBusy(true)
    const noun = item.capabilities.change_request_noun ?? "change request"
    try {
      const detail = await client.detail(item.ref)
      if (action === "merge") {
        if (!detail.permissions.merge || detail.state !== "open" || detail.draft || detail.mergeable === "conflicted") throw new Error(`This ${noun} cannot be merged`)
        const method = defaultMethod(detail.merge_methods ?? item.capabilities.merge_methods, lastMethod(item.ref))
        if (!method) throw new Error("No merge method is available")
        if (detail.merge_queue) {
          if (!item.capabilities.auto_merge || !detail.viewer.can_merge) throw new Error(`This ${noun} must go through its merge queue`)
          await client.setAutoMerge(item.ref, { method, expected_head_sha: detail.head_sha })
        } else { await client.merge(item.ref, { method, title: null, message: null, expected_head_sha: detail.head_sha }); changed?.(item.ref, { state: "merged" }) }
        rememberMethod(item.ref, method)
      } else {
        if (!detail.permissions.close || detail.state === "merged" || (action === "ready" && (detail.state !== "open" || !item.capabilities.drafts))) throw new Error(`You do not have permission to change this ${noun}`)
        await client.state(item.ref, action === "ready" ? "ready" : "open")
        changed?.(item.ref, action === "ready" ? { draft: false } : { state: "open" })
      }
      refresh()
    } catch (error) { toast.error(error instanceof Error ? error.message : String(error)) }
    finally { pending.current = false; setBusy(false) }
  }
  const { armed, ...confirm } = useInlineConfirm(() => { void sweep.close([requestKey(item.ref)]) })
  if (!sweep.visible || !item.capabilities.change_requests) return null
  const disabled = busy || sweep.busy
  return <div className="flex flex-wrap gap-1" aria-label={`Actions for ${item.capabilities.change_request_sigil ?? "#"}${item.ref.number}`}>
    {actions.includes("close") && <Button {...confirm} size="sm" variant="destructive" disabled={disabled} className="pointer-coarse:min-h-11" onPointerDown={event => sweep.start(item, event)} onClick={event => { if (event.detail === 0) confirm.onClick() }}>{armed ? "Confirm close?" : "Close"}</Button>}
    {actions.includes("merge") && item.capabilities.merge_methods.length > 0 && <ConfirmButton label="Merge" confirmation="Confirm merge?" size="sm" variant="outline" disabled={disabled} action={() => { void run("merge") }} />}
    {actions.includes("ready") && item.capabilities.drafts && <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={disabled} onClick={() => { void run("ready") }}>Ready for review</Button>}
    {actions.includes("reopen") && <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={disabled} onClick={() => { void run("reopen") }}>Reopen</Button>}
  </div>
}
