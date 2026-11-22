import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from "react"
import { CheckIcon, TagsIcon, UserPlusIcon } from "lucide-react"
import { toast } from "sonner"
import { DetailRow } from "#web/components/surfaces/details"
import { Button } from "#web/components/ui/button"
import { Popover, PopoverBody, PopoverContent, PopoverHeader, PopoverTitle, PopoverTrigger } from "#web/components/ui/popover"
import { Tooltip, TooltipContent, TooltipTrigger } from "#web/components/ui/tooltip"
import { useApp } from "@/store"
import type { ChangeRequestDetail, Descriptor, Label, Participant, RequestRef, Reviewer } from "@/integrations/schema"
import { useIntegrationRead } from "../use-read"
import { labelColors, mergeCandidates, overlayValue, type Overlay } from "./extras-model"

export const REVIEWERS_PERMISSION = "Requesting reviews requires write access to this repository"
export const LABELS_PERMISSION = "Changing labels requires triage access to this repository"
export const PEOPLE_FAILED = "Could not load people with access to this repository."
const NONE = "None"
const SEARCH_MS = 250
const OUTCOME_RINGS: Record<Reviewer["outcome"], string> = { requested: "ring-muted-foreground", approved: "ring-green-600", changes_requested: "ring-destructive", commented: "ring-blue-500", dismissed: "ring-muted" }
type Props = { request: RequestRef; detail: ChangeRequestDetail; descriptor: Descriptor; refresh: () => void }

function Picker({ label, disabled, reason, icon, children, open, setOpen }: { label: string; disabled: boolean; reason: string; icon: ReactNode; children: ReactNode; open: boolean; setOpen: (open: boolean) => void }) {
  return <Popover open={open} onOpenChange={setOpen}>
    <Tooltip><TooltipTrigger asChild><span><PopoverTrigger asChild><Button variant="ghost" size="icon-xs" aria-label={label} disabled={disabled} className="pointer-coarse:size-11">{icon}</Button></PopoverTrigger></span></TooltipTrigger><TooltipContent>{disabled ? reason : label}</TooltipContent></Tooltip>
    <PopoverContent className="w-80 max-w-[calc(100vw-2rem)] [&>p]:shrink-0 [&>[role=status]]:shrink-0" align="start" showCloseButton><PopoverHeader><PopoverTitle>{label}</PopoverTitle></PopoverHeader>{children}</PopoverContent>
  </Popover>
}

function Search({ label, query, setQuery, list }: { label: string; query: string; setQuery: (query: string) => void; list: string }) {
  return <input role="combobox" aria-label={label} aria-controls={list} aria-expanded aria-autocomplete="list" placeholder={label} value={query} className="w-full shrink-0 rounded border bg-background p-2 pointer-coarse:min-h-11" onChange={event => setQuery(event.target.value)} onKeyDown={event => {
    if (event.key === "ArrowDown") { event.preventDefault(); document.getElementById(list)?.querySelector<HTMLButtonElement>('button:not(:disabled)')?.focus() }
  }} />
}

function Options({ id, children }: { id: string; children: ReactNode }) {
  return <PopoverBody id={id} role="listbox" aria-multiselectable className="max-h-64 space-y-1" onKeyDown={event => {
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return
    const rows = [...event.currentTarget.querySelectorAll<HTMLButtonElement>('button:not(:disabled)')]
    const index = rows.findIndex(row => row === document.activeElement)
    const next = event.key === "Home" ? 0 : event.key === "End" ? rows.length - 1 : (index + (event.key === "ArrowDown" ? 1 : -1) + rows.length) % rows.length
    event.preventDefault()
    rows[next]?.focus()
  }}>{children}</PopoverBody>
}

export function ReviewersRow({ request, detail, refresh }: Props) {
  const client = useApp(state => state.integrationsClient)
  const { host, repo, number } = request
  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState("")
  const [search, setSearch] = useState("")
  const [busy, setBusy] = useState(false)
  const pending = useRef(false)
  const [overlay, setOverlay] = useState<Overlay<Reviewer[]> | null>(null)
  useEffect(() => { if (overlay && overlay.signature !== JSON.stringify(detail.reviewers)) setOverlay(null) }, [detail.reviewers, overlay])
  const reviewers = overlayValue(detail.reviewers, overlay)
  const requested = reviewers.filter(person => person.outcome === "requested")
  const load = useCallback(() => client.reviewerCandidates({ host, repo, number }, ""), [client, host, repo, number])
  const first = useIntegrationRead(load, open)
  useEffect(() => {
    if (!first.data?.truncated) return
    const timer = setTimeout(() => setSearch(query.trim()), SEARCH_MS)
    return () => clearTimeout(timer)
  }, [query, first.data?.truncated])
  const loadSearch = useCallback(() => client.reviewerCandidates({ host, repo, number }, search), [client, host, repo, number, search])
  const remote = useIntegrationRead(loadSearch, open && !!first.data?.truncated && !!search)
  const searching = !!first.data?.truncated && !!query.trim() && (search !== query.trim() || (!remote.data && !remote.error))
  const candidates = mergeCandidates(requested, [...(first.data?.items ?? []), ...(search === query.trim() ? remote.data?.items ?? [] : [])], detail.author?.login, query)
  const error = first.error ?? (search === query.trim() ? remote.error : null)
  const id = useId()
  const allowed = detail.viewer.can_merge
  const toggle = async (person: Participant) => {
    if (pending.current || !allowed) return
    pending.current = true
    setBusy(true)
    const on = !requested.some(item => item.login === person.login && item.team === person.team)
    const input = { login: person.login, team: person.team }
    try {
      await client.setReviewers(request, { add: on ? [input] : [], remove: on ? [] : [input] })
      setOverlay({ signature: JSON.stringify(detail.reviewers), value: [...reviewers.filter(item => item.login !== person.login || item.team !== person.team), ...(on ? [{ ...person, outcome: "requested" as const }] : [])] })
      toast.success(on ? `Review requested from ${person.login}` : `Removed review request for ${person.login}`)
      refresh()
    } catch { toast.error(on ? `Could not request a review from ${person.login}` : `Could not remove the review request for ${person.login}`) }
    finally { pending.current = false; setBusy(false) }
  }
  return <DetailRow name="Reviewers"><div className="flex flex-wrap items-center gap-2">
    {!reviewers.length && <span className="text-muted-foreground">{NONE}</span>}
    {reviewers.map(person => <Tooltip key={`${person.team}:${person.login}`}><TooltipTrigger asChild><span tabIndex={0} aria-label={`${person.login}, ${person.outcome.replaceAll("_", " ")}`} className={`inline-flex size-6 items-center justify-center rounded-full bg-muted text-[0.65rem] uppercase ring-2 ${OUTCOME_RINGS[person.outcome]}`}>{person.login.split("/").at(-1)!.slice(0, 2)}</span></TooltipTrigger><TooltipContent>{person.login}: {person.outcome.replaceAll("_", " ")}</TooltipContent></Tooltip>)}
    <Picker label="Change reviewers" disabled={!allowed} reason={REVIEWERS_PERMISSION} icon={<UserPlusIcon />} open={open} setOpen={setOpen}>
      <Search label="Search people with access" query={query} setQuery={setQuery} list={id} />
      {error != null && <p role="alert">{PEOPLE_FAILED} {error instanceof Error ? error.message : String(error)}</p>}
      {(!first.data || searching) && !error && <div role="status" aria-label="Loading people with access" className="space-y-2">{[0, 1, 2].map(row => <div key={row} className="h-8 rounded bg-muted" />)}</div>}
      <Options id={id}>{candidates.map(person => {
        const asked = requested.some(item => item.login === person.login && item.team === person.team)
        return <Button key={`${person.team}:${person.login}`} role="option" aria-selected={asked} variant="ghost" className="h-auto w-full justify-start whitespace-normal py-2 pointer-coarse:min-h-11" disabled={busy} onClick={() => { void toggle(person) }}>{asked && <CheckIcon aria-label="Already asked" className="size-4" />}<span>{person.login}{person.name && <span className="ml-1 text-muted-foreground">{person.name}</span>}</span>{person.team && <span className="rounded border px-1 text-xs">team</span>}</Button>
      })}</Options>
      {first.data && !searching && !candidates.length && !error && <p className="text-sm text-muted-foreground">{query.trim() ? "Nobody with access matches that." : "Nobody else has access to this repository."}</p>}
    </Picker>
  </div></DetailRow>
}

function LabelChip({ label }: { label: Label }) { return <span className="rounded-full border px-2 py-0.5 text-xs" style={labelColors(label.color)}>{label.name}</span> }

export function LabelsRow({ request, detail, descriptor, refresh }: Props) {
  const client = useApp(state => state.integrationsClient)
  const { host, repo } = request
  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState("")
  const [busy, setBusy] = useState(false)
  const pending = useRef(false)
  const [overlay, setOverlay] = useState<Overlay<Label[]> | null>(null)
  useEffect(() => { if (overlay && overlay.signature !== JSON.stringify(detail.labels)) setOverlay(null) }, [detail.labels, overlay])
  const labels = overlayValue(detail.labels, overlay)
  const load = useCallback(() => client.labels({ host, repo }), [client, host, repo])
  const { data, error } = useIntegrationRead(load, open)
  const all = [...new Map([...labels, ...(data?.items ?? [])].map(label => [label.name, label])).values()]
  const candidates = all.filter(label => label.name.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase()))
  const id = useId()
  const toggle = async (label: Label) => {
    if (pending.current || !detail.viewer.can_triage) return
    pending.current = true
    setBusy(true)
    const on = !labels.some(item => item.name === label.name)
    try {
      await client.setLabels(request, { add: on ? [label.name] : [], remove: on ? [] : [label.name] })
      setOverlay({ signature: JSON.stringify(detail.labels), value: on ? [...labels, label] : labels.filter(item => item.name !== label.name) })
      refresh()
    } catch { toast.error(on ? `Could not add label ${label.name}` : `Could not remove label ${label.name}`) }
    finally { pending.current = false; setBusy(false) }
  }
  return <DetailRow name="Labels"><div className="flex flex-wrap items-center gap-1.5">
    {!labels.length && <span className="text-muted-foreground">{NONE}</span>}
    {labels.map(label => <LabelChip key={label.name} label={label} />)}
    <Picker label="Change labels" disabled={!detail.viewer.can_triage} reason={LABELS_PERMISSION} icon={<TagsIcon />} open={open} setOpen={setOpen}>
      <Search label="Search labels" query={query} setQuery={setQuery} list={id} />
      {error != null && <p role="alert">{error instanceof Error ? error.message : String(error)}</p>}
      {!data && !error && <p role="status">Loading labels…</p>}
      <Options id={id}>{candidates.map(label => {
        const applied = labels.some(item => item.name === label.name)
        return <Button key={label.name} role="option" aria-selected={applied} variant="ghost" disabled={busy} className="w-full justify-start pointer-coarse:min-h-11" onClick={() => { void toggle(label) }}>{applied && <CheckIcon className="size-4" />}<LabelChip label={label} /></Button>
      })}</Options>
      {data && !candidates.length && <p className="text-sm text-muted-foreground">{all.length ? "No label matches that." : "This repository has no labels."}</p>}
      {data?.truncated && <p className="text-xs text-muted-foreground">There are more labels than are listed here. Apply the rest on {descriptor.name}.</p>}
    </Picker>
  </div></DetailRow>
}
