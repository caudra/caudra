import { useEffect, useId, useState, type KeyboardEvent, type ReactNode } from "react"
import { cn } from "cn"
import { PlusIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Input } from "#web/components/ui/input"
import { Field } from "#web/env/env-sections"
import { useAutoFocus } from "#web/lib/soft-keyboard"
import type { ItemSet } from "@/spaces/api"
import type { ChoiceGroup } from "@/spaces/choices"
import { namesIn } from "@/spaces/model"
import {
  addName,
  ALL_EXCEPT_THESE,
  ALL_EXCEPT_THESE_DETAIL,
  FILTER_OR_TYPE,
  LIST_FAILED,
  notAdded,
  ONLY_THESE,
  ONLY_THESE_DETAIL,
  READING_LIST,
  TYPE_A_NAME,
  TYPE_INSTEAD,
} from "@/spaces/text"

const FORMS = ["unset", "only", "except"] as const
type Form = (typeof FORMS)[number]
/** The longest name that fits beside another one. */
const HALF_WIDTH = 28

/** What can be chosen, or why there is nothing to choose from yet. */
export type Choices = ChoiceGroup[] | "reading" | "failed"

const setOf = (form: Form, names: string[]): ItemSet | undefined => (form === "unset" ? undefined : form === "only" ? { only: names } : { except: names })

function Names({ names, chosen, toggle }: { names: string[]; chosen: string[]; toggle: (name: string) => void }) {
  return (
    <ul className={cn("grid", names.every(({ length }) => length <= HALF_WIDTH) && "sm:grid-cols-2 sm:gap-x-3")}>
      {names.map((name) => (
        <li key={name}>
          <label className="flex min-h-8 cursor-pointer items-center gap-2 py-1 pointer-coarse:min-h-11">
            <Checkbox checked={chosen.includes(name)} onCheckedChange={() => toggle(name)} data-testid="set-name" data-name={name} />
            <span className="min-w-0 font-mono text-xs break-all">{name}</span>
          </label>
        </li>
      ))}
    </ul>
  )
}

/**
 * The one control for a limit that names items: leave it to the spaces around, allow only some names, or all but some.
 * Names are checked in the list or typed. Those that match no choice stay at its top, also once they are unchecked.
 */
export function SetEditor({ label, value, onChange, groups, unset, spelling, problem, children }: {
  label: string
  /** What the editor starts from, undefined for a space that sets nothing itself. */
  value: ItemSet | undefined
  /** Takes the set as `unfinished` while the field holds a name that is neither listed nor added, so no save drops it. */
  onChange: (value: ItemSet | undefined, unfinished: boolean) => void
  groups: Choices
  /** What setting nothing means here. */
  unset: { label: string; detail?: string }
  spelling?: string
  problem: string | null
  /** What else to say of the list. */
  children?: ReactNode
}) {
  const id = useId()
  const focusChosen = useAutoFocus<HTMLInputElement>(undefined, true)
  const [form, setForm] = useState<Form>(value === undefined ? "unset" : "only" in value ? "only" : "except")
  const [names, setNames] = useState(() => (value ? namesIn(value) : []))
  const [typed, setTyped] = useState(names)
  const [filter, setFilter] = useState("")
  const listed = Array.isArray(groups) ? groups : []
  const choices = new Set(listed.flatMap((group) => group.names))
  const sought = filter.trim()
  const lists = [{ group: null, names: typed.filter((name) => !choices.has(name)) }, ...listed]
    .map(({ group, names }) => ({ group, names: names.filter((name) => name.toLowerCase().includes(sought.toLowerCase())) }))
    .filter((list) => list.names.length > 0)
  const addable = sought !== "" && !choices.has(sought) && !typed.includes(sought)
  const waiting = form !== "unset" && sought !== "" && lists.length === 0
  const forms = {
    unset,
    only: { label: ONLY_THESE, detail: ONLY_THESE_DETAIL },
    except: { label: ALL_EXCEPT_THESE, detail: ALL_EXCEPT_THESE_DETAIL },
  }

  useEffect(() => { onChange(setOf(form, names), waiting) }, [form, names, waiting])

  const toggle = (name: string) => setNames(names.includes(name) ? names.filter((known) => known !== name) : [...names, name].sort())
  const add = () => {
    if (sought === "") return
    if (addable) setTyped([sought, ...typed])
    if (!names.includes(sought)) toggle(sought)
    setFilter("")
  }
  /** Adds the typed name on Enter, which would save the form around the field. */
  const addOnEnter = (event: KeyboardEvent) => {
    if (event.key !== "Enter" || event.nativeEvent.isComposing) return
    event.preventDefault()
    add()
  }
  /** The dialog opens on the radios, where an Enter that is still held down would save it unseen. */
  const saveNothing = (event: KeyboardEvent) => { if (event.key === "Enter") event.preventDefault() }

  return (
    <div className="flex flex-col gap-3" data-testid="set-editor">
      <div role="radiogroup" aria-label={label} onKeyDown={saveNothing} className="flex flex-col gap-1.5">
        {FORMS.map((known) => (
          <label key={known} className="flex min-h-11 cursor-pointer items-start gap-2 rounded-lg border p-2.5 text-sm has-checked:border-primary has-checked:bg-primary/5 has-focus-visible:ring-2 has-focus-visible:ring-ring">
            <input
              ref={form === known ? focusChosen : undefined}
              type="radio"
              name={id}
              checked={form === known}
              onChange={() => setForm(known)}
              aria-describedby={forms[known].detail && `${id}-${known}`}
              className="mt-0.5 size-4 shrink-0 accent-primary"
              data-testid={`set-form-${known}`}
            />
            <span className="flex min-w-0 flex-col gap-0.5">
              <span className="font-medium">{forms[known].label}</span>
              {forms[known].detail && <span id={`${id}-${known}`} className="text-xs wrap-anywhere text-muted-foreground">{forms[known].detail}</span>}
            </span>
          </label>
        ))}
      </div>
      {children}
      {form !== "unset" && (
        <div className="flex flex-col gap-2">
          <Sticky className="-mx-1 flex flex-col gap-1.5 px-1 py-1">
            <Field id={`${id}-filter`} label={listed.length === 0 && groups !== "reading" ? TYPE_A_NAME : FILTER_OR_TYPE} hint={spelling} problem={problem}>
              <Input
                id={`${id}-filter`}
                value={filter}
                autoComplete="off"
                autoCapitalize="none"
                spellCheck={false}
                enterKeyHint="done"
                aria-invalid={problem !== null}
                aria-describedby={problem ?? spelling ? `${id}-filter-hint` : undefined}
                onChange={(event) => setFilter(event.target.value)}
                onKeyDown={addOnEnter}
                className="pointer-coarse:min-h-11"
                data-testid="set-filter"
              />
            </Field>
            {addable && (
              <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                <Button type="button" variant="outline" size="sm" className="h-auto min-h-7 max-w-full whitespace-normal pointer-coarse:min-h-11" onClick={add} data-testid="set-add">
                  <PlusIcon aria-hidden />
                  <span className="min-w-0 break-all">{addName(sought)}</span>
                </Button>
                {waiting && <p className="text-xs wrap-anywhere text-muted-foreground" data-testid="set-waiting">{notAdded(sought)}</p>}
              </div>
            )}
          </Sticky>
          {groups === "reading" && <p role="status" className="text-xs text-muted-foreground">{READING_LIST}</p>}
          {groups === "failed" && <Notice tone="warning" data-testid="set-list-failed">{`${LIST_FAILED} ${TYPE_INSTEAD}`}</Notice>}
          {lists.map(({ group, names: shown }) => (
            <section key={String(group)} aria-label={group || undefined}>
              {group && <h3 className="pt-1 text-xs font-medium text-muted-foreground">{group}</h3>}
              <Names names={shown} chosen={names} toggle={toggle} />
            </section>
          ))}
        </div>
      )}
    </div>
  )
}
