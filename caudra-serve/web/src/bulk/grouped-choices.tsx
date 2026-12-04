import { useId } from "react"
import { SearchIcon } from "lucide-react"

import { Sticky, StickyStack } from "#web/components/surfaces/sticky"
import { Checkbox } from "#web/components/ui/checkbox"
import { Input } from "#web/components/ui/input"
import { Label } from "#web/components/ui/label"

const TALL = "pointer-coarse:min-h-11"
/** Bleeds a sticky header across the dialog body's side padding, so rows never show beside it. */
const BLEED = "-mx-4 px-4"

/** One thing the dialog can copy, disabled with why when it can't be. */
export interface Choice {
  id: string
  title: string
  detail: string
  disabled: boolean
}

export interface ChoiceGroup {
  id: string
  title: string
  choices: Choice[]
}

export function SearchBox({ label, value, onChange, testId }: { label: string; value: string; onChange: (value: string) => void; testId: string }) {
  return (
    <div className="relative">
      <SearchIcon aria-hidden className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
      <Input type="search" aria-label={label} placeholder={label} value={value} onChange={(event) => onChange(event.target.value)} className={`pl-8 ${TALL}`} data-testid={testId} />
    </div>
  )
}

/** `groups` with the choices matching every word of `query`, leaving out groups with none. */
function matching(groups: readonly ChoiceGroup[], query: string): ChoiceGroup[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  return groups.flatMap((group) => {
    const choices = group.choices.filter((choice) => words.every((word) => `${group.title} ${choice.title} ${choice.id}`.toLowerCase().includes(word)))
    return choices.length === 0 ? [] : [{ ...group, choices }]
  })
}

interface GroupedChoicesProps {
  label: string
  search: string
  query: string
  onQuery: (query: string) => void
  groups: readonly ChoiceGroup[]
  selected: ReadonlySet<string>
  onSelect: (selected: ReadonlySet<string>) => void
  noMatch: string
}

/** Boxes for any number of choices, under a search and a label per group that stay in sight as the list scrolls. A
 * group's box chooses or clears every choice the search shows in it, skipping the disabled ones. */
export function GroupedChoices({ label, search, query, onQuery, groups, selected, onSelect, noMatch }: GroupedChoicesProps) {
  const shown = matching(groups, query)
  const set = (ids: readonly string[], on: boolean) => {
    const next = new Set(selected)
    for (const id of ids) {
      if (on) next.add(id)
      else next.delete(id)
    }
    onSelect(next)
  }
  return (
    <StickyStack header={<SearchBox label={search} value={query} onChange={onQuery} testId="bulk-apply-setting-search" />} className={`${BLEED} pb-2`} data-testid="bulk-apply-search-bar">
      {shown.length === 0 && <p className="text-muted-foreground">{noMatch}</p>}
      <div role="group" aria-label={label} className="flex flex-col gap-2" data-testid="bulk-apply-choices">
        {shown.map((group) => <Group key={group.id} group={group} selected={selected} set={set} />)}
      </div>
    </StickyStack>
  )
}

function Group({ group, selected, set }: { group: ChoiceGroup; selected: ReadonlySet<string>; set: (ids: readonly string[], on: boolean) => void }) {
  const id = useId()
  const selectable = group.choices.filter((choice) => !choice.disabled).map((choice) => choice.id)
  const chosen = selectable.filter((choice) => selected.has(choice)).length
  const all = chosen === 0 ? false : chosen === selectable.length ? true : "indeterminate"
  return (
    <section aria-labelledby={`${id}-title`} data-testid="bulk-apply-group" data-group={group.id}>
      <Sticky className={`${BLEED} flex items-center gap-2 py-1.5 ${TALL}`}>
        <Checkbox id={`${id}-all`} checked={all} disabled={selectable.length === 0} onCheckedChange={() => set(selectable, all !== true)} data-testid="bulk-apply-group-toggle" />
        <Label id={`${id}-title`} htmlFor={`${id}-all`} className="text-xs font-semibold tracking-wide text-muted-foreground uppercase">{group.title}</Label>
      </Sticky>
      <ul className="flex flex-col divide-y">
        {group.choices.map((choice) => (
          <li key={choice.id} className={`flex items-start gap-3 py-2 has-disabled:opacity-60 ${TALL}`} data-testid="bulk-apply-choice" data-key={choice.id}>
            <Checkbox
              id={`${id}-${choice.id}`}
              checked={selected.has(choice.id)}
              disabled={choice.disabled}
              onCheckedChange={(checked) => set([choice.id], checked === true)}
              aria-describedby={`${id}-${choice.id}-detail`}
              className="mt-0.5 pointer-coarse:mt-0"
            />
            <span className="flex min-w-0 flex-col">
              <Label htmlFor={`${id}-${choice.id}`} className="font-medium break-words">{choice.title}</Label>
              <span id={`${id}-${choice.id}-detail`} className="text-xs break-words text-muted-foreground">{choice.detail}</span>
            </span>
          </li>
        ))}
      </ul>
    </section>
  )
}
