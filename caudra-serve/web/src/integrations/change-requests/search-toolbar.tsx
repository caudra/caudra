import { useId, useState } from "react"
import { CheckIcon } from "lucide-react"
import { Button } from "#web/components/ui/button"
import { Popover, PopoverBody, PopoverContent, PopoverHeader, PopoverTitle, PopoverTrigger } from "#web/components/ui/popover"
import type { SearchRow, SearchPreferences } from "./search-model"
import { searchPreferencesSchema, SORTS } from "./search-model"
import { parseSearch, rewriteQualifier, type Qualifier } from "./search-query"

function LoadedPicker({ name, options, selected, choose, multiple = false }: { name: string; options: string[]; selected: string[]; choose: (value: string) => void; multiple?: boolean }) {
  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState("")
  const id = useId()
  const shown = [...new Set([...selected, ...options])].filter(option => option.toLowerCase().includes(query.toLowerCase()))
  return <Popover open={open} onOpenChange={setOpen}>
    <PopoverTrigger asChild><Button variant="outline" className="pointer-coarse:min-h-11">{name}{selected.length ? ` (${selected.length})` : ""}</Button></PopoverTrigger>
    <PopoverContent className="w-72" align="start" showCloseButton>
      <PopoverHeader><PopoverTitle>{name}</PopoverTitle></PopoverHeader>
      <input role="combobox" aria-label={`Search ${name.toLowerCase()}`} aria-expanded aria-controls={id} aria-autocomplete="list" value={query} onChange={event => setQuery(event.target.value)} onKeyDown={event => { if (event.key === "ArrowDown") { event.preventDefault(); document.getElementById(id)?.querySelector<HTMLButtonElement>("button")?.focus() } }} className="w-full shrink-0 rounded border bg-background p-2 pointer-coarse:min-h-11" />
      <PopoverBody id={id} role="listbox" aria-label={name} aria-multiselectable={multiple} className="max-h-64" onKeyDown={event => {
        if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return
        const options = [...event.currentTarget.querySelectorAll<HTMLButtonElement>("button")]
        const index = options.findIndex(option => option === document.activeElement)
        event.preventDefault()
        options[(index + (event.key === "ArrowDown" ? 1 : -1) + options.length) % options.length]?.focus()
      }}>
        {shown.map(option => <Button key={option} role="option" aria-selected={selected.includes(option)} variant="ghost" className="w-full justify-start pointer-coarse:min-h-11" onClick={() => { choose(option); if (!multiple) setOpen(false) }}>{selected.includes(option) && <CheckIcon className="size-4" />}{option}</Button>)}
        {!shown.length && <p className="p-2 text-sm text-muted-foreground">No matches in the loaded results.</p>}
      </PopoverBody>
    </PopoverContent>
  </Popover>
}

export function SearchToolbar({ text, setText, submit, noun, preferences, setPreferences, rows }: { text: string; setText: (text: string, immediate?: boolean) => void; submit: () => void; noun: string; preferences: SearchPreferences; setPreferences: (preferences: SearchPreferences) => void; rows: SearchRow[] }) {
  const { filters } = parseSearch(text)
  const qualify = (key: Qualifier, values: string[]) => setText(rewriteQualifier(text, key, values), true)
  return <div className="space-y-3">
    <input aria-label={`Search ${noun}s`} placeholder={`Search ${noun}s, or label:bug`} value={text} onChange={event => setText(event.target.value)} onKeyDown={event => { if (event.key === "Enter" && !event.nativeEvent.isComposing) submit() }} className="w-full rounded border bg-background p-2 pointer-coarse:min-h-11" />
    <div className="flex flex-wrap gap-3">
      <div role="tablist" aria-label="Involvement" className="flex flex-wrap gap-1">{(["all", "reviewing", "authored"] as const).map(value => <Button key={value} role="tab" aria-selected={preferences.involvement === value} variant={preferences.involvement === value ? "secondary" : "ghost"} className="pointer-coarse:min-h-11" onClick={() => setPreferences({ ...preferences, involvement: value })}>{value.charAt(0).toUpperCase() + value.slice(1)}</Button>)}</div>
      <div role="tablist" aria-label="State" className="flex flex-wrap gap-1">{(["open", "closed", "merged", "all"] as const).map(value => <Button key={value} role="tab" aria-selected={preferences.state === value} variant={preferences.state === value ? "secondary" : "ghost"} className="pointer-coarse:min-h-11" onClick={() => setPreferences({ ...preferences, state: value })}>{value.charAt(0).toUpperCase() + value.slice(1)}</Button>)}</div>
    </div>
    <div className="flex flex-wrap gap-2">
      <label className="space-x-1">Draft <select aria-label="Draft" className="rounded border bg-background p-1 pointer-coarse:min-h-11" value={filters.draft === null ? "" : String(filters.draft)} onChange={event => qualify("draft", event.target.value ? [event.target.value] : [])}><option value="">All</option><option value="true">Drafts only</option><option value="false">Hide drafts</option></select></label>
      <label className="space-x-1">Review <select aria-label="Review" className="rounded border bg-background p-1 pointer-coarse:min-h-11" value={filters.review ?? ""} onChange={event => qualify("review", event.target.value ? [event.target.value] : [])}><option value="">All</option><option value="approved">Approved</option><option value="changes_requested">Changes requested</option><option value="required">Required</option><option value="none">None</option></select></label>
      <label className="space-x-1">Checks <select aria-label="Checks" className="rounded border bg-background p-1 pointer-coarse:min-h-11" value={filters.checks ?? ""} onChange={event => qualify("checks", event.target.value ? [event.target.value] : [])}><option value="">All</option><option value="success">Passing</option><option value="failure">Failing</option><option value="pending">Pending</option></select></label>
      <LoadedPicker name="Author" options={rows.flatMap(row => row.author ? [row.author.login] : [])} selected={filters.author ? [filters.author] : []} choose={value => qualify("author", value === filters.author ? [] : [value])} />
      <LoadedPicker name="Labels" options={rows.flatMap(row => row.labels.map(label => label.name))} selected={filters.labels} multiple choose={value => qualify("label", filters.labels.includes(value) ? filters.labels.filter(label => label !== value) : [...filters.labels, value])} />
      <label className="space-x-1">Sort <select aria-label="Sort" className="rounded border bg-background p-1 pointer-coarse:min-h-11" value={preferences.sort} onChange={event => setPreferences({ ...preferences, sort: searchPreferencesSchema.shape.sort.parse(event.target.value) })}>{Object.entries(SORTS).map(([value, label]) => <option key={value} value={value}>{label}</option>)}</select></label>
    </div>
  </div>
}
