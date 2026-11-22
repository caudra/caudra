import { useId, useState } from "react"
import { CheckIcon } from "lucide-react"
import { FilterDisclosure, FilterGroup } from "#web/components/surfaces/filter-disclosure"
import { Button } from "#web/components/ui/button"
import { Popover, PopoverBody, PopoverContent, PopoverHeader, PopoverTitle, PopoverTrigger } from "#web/components/ui/popover"
import type { SearchRow, SearchPreferences } from "./search-model"
import { DEFAULT_SEARCH_PREFERENCES, searchPreferencesSchema, SORTS } from "./search-model"
import { parseSearch, rewriteQualifier, type Qualifier } from "./search-query"

const FILTER_QUALIFIERS: Qualifier[] = ["draft", "review", "checks", "author", "label"]
const SELECT = "h-8 w-44 min-w-0 rounded-md border bg-background px-2 text-sm pointer-coarse:min-h-11"
const FIELD = "flex items-center justify-between gap-2 text-sm"
const capitalized = (value: string) => value.charAt(0).toUpperCase() + value.slice(1)

function LoadedPicker({ name, options, selected, choose, multiple = false }: { name: string; options: string[]; selected: string[]; choose: (value: string) => void; multiple?: boolean }) {
  const [open, setOpen] = useState(false)
  const [query, setQuery] = useState("")
  const id = useId()
  const shown = [...new Set([...selected, ...options])].filter(option => option.toLowerCase().includes(query.toLowerCase()))
  return <Popover open={open} onOpenChange={setOpen}>
    <PopoverTrigger asChild><Button variant="outline" size="sm" className="flex-1 pointer-coarse:min-h-11">{name}{selected.length ? ` (${selected.length})` : ""}</Button></PopoverTrigger>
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

function Choices<T extends string>({ name, values, chosen, choose }: { name: string; values: readonly T[]; chosen: T; choose: (value: T) => void }) {
  return <div role="tablist" aria-label={name} className="flex flex-wrap gap-1">
    {values.map(value => <Button key={value} role="tab" size="sm" aria-selected={chosen === value} variant={chosen === value ? "secondary" : "ghost"} className="pointer-coarse:min-h-11" onClick={() => choose(value)}>{capitalized(value)}</Button>)}
  </div>
}

export function SearchToolbar({ text, setText, submit, noun, preferences, setPreferences, rows }: { text: string; setText: (text: string, immediate?: boolean) => void; submit: () => void; noun: string; preferences: SearchPreferences; setPreferences: (preferences: SearchPreferences) => void; rows: SearchRow[] }) {
  const { filters } = parseSearch(text)
  const qualify = (key: Qualifier, values: string[]) => setText(rewriteQualifier(text, key, values), true)
  const active = [preferences.involvement !== DEFAULT_SEARCH_PREFERENCES.involvement, filters.draft !== null, filters.review, filters.checks, filters.author, filters.labels.length > 0].filter(Boolean).length
  const reset = () => {
    setText(FILTER_QUALIFIERS.reduce((source, key) => rewriteQualifier(source, key, []), text), true)
    setPreferences({ ...preferences, involvement: DEFAULT_SEARCH_PREFERENCES.involvement })
  }
  return <div className="@container flex flex-col gap-2">
    <input aria-label={`Search ${noun}s`} placeholder={`Search ${noun}s, or label:bug`} value={text} onChange={event => setText(event.target.value)} onKeyDown={event => { if (event.key === "Enter" && !event.nativeEvent.isComposing) submit() }} className="w-full rounded-md border bg-background px-2 py-1.5 pointer-coarse:min-h-11" />
    <div className="flex flex-wrap items-center gap-2">
      <Choices name="State" values={searchPreferencesSchema.shape.state.options} chosen={preferences.state} choose={state => setPreferences({ ...preferences, state })} />
      <FilterDisclosure active={active} onReset={reset} className="ml-auto">
        <FilterGroup title="Involvement">
          <Choices name="Involvement" values={searchPreferencesSchema.shape.involvement.options} chosen={preferences.involvement} choose={involvement => setPreferences({ ...preferences, involvement })} />
        </FilterGroup>
        <FilterGroup title="Status">
          <label className={FIELD}>Draft <select aria-label="Draft" className={SELECT} value={filters.draft === null ? "" : String(filters.draft)} onChange={event => qualify("draft", event.target.value ? [event.target.value] : [])}><option value="">All</option><option value="true">Drafts only</option><option value="false">Hide drafts</option></select></label>
          <label className={FIELD}>Review <select aria-label="Review" className={SELECT} value={filters.review ?? ""} onChange={event => qualify("review", event.target.value ? [event.target.value] : [])}><option value="">All</option><option value="approved">Approved</option><option value="changes_requested">Changes requested</option><option value="required">Required</option><option value="none">None</option></select></label>
          <label className={FIELD}>Checks <select aria-label="Checks" className={SELECT} value={filters.checks ?? ""} onChange={event => qualify("checks", event.target.value ? [event.target.value] : [])}><option value="">All</option><option value="success">Passing</option><option value="failure">Failing</option><option value="pending">Pending</option></select></label>
        </FilterGroup>
        <FilterGroup title="People and labels">
          <div className="flex gap-2">
            <LoadedPicker name="Author" options={rows.flatMap(row => row.author ? [row.author.login] : [])} selected={filters.author ? [filters.author] : []} choose={value => qualify("author", value === filters.author ? [] : [value])} />
            <LoadedPicker name="Labels" options={rows.flatMap(row => row.labels.map(label => label.name))} selected={filters.labels} multiple choose={value => qualify("label", filters.labels.includes(value) ? filters.labels.filter(label => label !== value) : [...filters.labels, value])} />
          </div>
        </FilterGroup>
        <label className={`${FIELD} border-t pt-3`}>Sort <select aria-label="Sort" className={SELECT} value={preferences.sort} onChange={event => setPreferences({ ...preferences, sort: searchPreferencesSchema.shape.sort.parse(event.target.value) })}>{Object.entries(SORTS).map(([value, label]) => <option key={value} value={value}>{label}</option>)}</select></label>
      </FilterDisclosure>
    </div>
  </div>
}
