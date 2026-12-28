import { useEffect, useId, useMemo, useState, type KeyboardEvent, type ReactNode } from "react"

import { useDebounced } from "#web/hooks/use-debounced"
import { useAutoFocus } from "#web/lib/soft-keyboard"
import { entriesIn, useActivity, useBlockers, useLists } from "#web/spaces/entries"
import { EntryField, matching, type Entry, type Said } from "#web/spaces/entry-field"
import { sayWebsite, siteOfLink } from "#web/spaces/website-entry"
import type { ItemSet, SetPart, SpaceId } from "@/spaces/api"
import { covering, namesIn, withNames, withoutNames } from "@/spaces/model"
import {
  ALL_EXCEPT_THESE,
  ALL_EXCEPT_THESE_DETAIL,
  alreadyCovers,
  blockedBy,
  coveredBy,
  ONLY_THESE,
  ONLY_THESE_DETAIL,
  partTitle,
  PASTE_OR_TYPE,
  SEARCH_OR_PASTE,
  SEARCH_OR_TYPE,
  spellingText,
  TYPE_A_NAME,
} from "@/spaces/text"

const FORMS = ["unset", "only", "except"] as const
type Form = (typeof FORMS)[number]
const NOTHING_OPENED = "No website was opened here yet. Paste a link or type one."
const NOTHING_KNOWN = "Nothing to choose from yet. Type a name."
const TICK_NAMES = "Tick a name to add it, or tick it again to leave it out."
const OTHER_NAMES = "Blocking a model also blocks its other names, such as a dated release."
const CHECK_NAME_MS = 300

const setOf = (form: Form, names: string[]): ItemSet | undefined => (form === "unset" ? undefined : form === "only" ? { only: names } : { except: names })

interface NameContext {
  part: SetPart
  only: boolean
  names: string[]
  known: Entry[]
  /** Whether the list has something for the text. */
  finds: boolean
  /** Whether the text is a search that something was ticked by. */
  searched: boolean
}

/** What the field says of a name, and the name it adds, null while it cannot add it. `held` says that the limit covers it already. */
function sayName(text: string, { part, only, names, known, finds, searched }: NameContext): { said: Said; name: string | null; held?: boolean } {
  const name = text.trim()
  const lower = name.toLowerCase()
  if (name === "") return { said: { text: names.length > 0 ? (spellingText(part) ?? (!only && part.startsWith("models.") ? OTHER_NAMES : TICK_NAMES)) : only ? "Nothing is picked yet, so agents here could use none of them." : "Nothing is picked yet, so this blocks none of them." }, name: null }
  const holder = names.find((entry) => covering(part, entry)(name))
  if (holder !== undefined) return { said: { text: alreadyCovers(holder, name) }, name: null, held: true }
  if (known.some(({ id }) => id === name)) return { said: { text: `${name} is not picked yet.` }, name }
  if (known.some((entry) => entry.id.toLowerCase() === lower || entry.name?.toLowerCase() === lower)) return { said: { text: "Pick it below, as a limit needs the exact ID.", finds }, name: null }
  if (finds) return { said: { text: searched ? "Pick more below, or add the name as you wrote it." : "Pick one below, add the name as you wrote it, or clear the search to save.", finds }, name }
  return { said: { text: `Nothing here is called ${name} yet. You can still add it.` }, name }
}

/**
 * The one control for a limit that names things: leave it to the spaces around, allow only some, or all but some. They are
 * ticked in the list, pasted or typed. Those in the limit already stand first, also once their tick is gone.
 */
export function SetEditor({ part, space, value, onChange, unset, above, problem, children }: {
  part: SetPart
  space: SpaceId
  /** What the editor starts from, undefined for a space that sets nothing itself. */
  value: ItemSet | undefined
  /** `unfinished` while the field holds a text that is not added, so no save drops it. */
  onChange: (value: ItemSet | undefined, unfinished: boolean) => void
  /** What setting nothing means here. */
  unset: { label: string; detail?: string }
  /** The parent whose limits still hold after this change, if any. */
  above: SpaceId | null
  problem: string | null
  /** What else to say of the list. */
  children?: ReactNode
}) {
  const id = useId()
  const focusChosen = useAutoFocus<HTMLInputElement>(undefined, true)
  const [form, setForm] = useState<Form>(value === undefined ? "unset" : "only" in value ? "only" : "except")
  const [names, setNames] = useState(() => (value ? namesIn(value) : []))
  const [first, setFirst] = useState(names)
  const { lists, status } = useLists(part, useActivity(space), { first })
  const [text, setText] = useState("")
  /** Whether something was ticked while the text stood there, so the text is a search and no name to add. */
  const [searched, setSearched] = useState(false)
  const [link, setLink] = useState<string | null>(null)
  const websites = part === "websites"
  const known = useMemo(() => entriesIn(lists), [lists])
  const items = useMemo(() => known.map((entry) => entry.id), [known])
  const wholes = useMemo(() => lists.flatMap(({ whole }) => whole ?? []), [lists])
  const only = form === "only"
  const { said, name, held = false } = websites
    ? sayWebsite(text, { only, names, known: items, link })
    : sayName(text, { part, only, names, known: [...known, ...wholes.map((id) => ({ id }))], finds: matching(lists, text).length > 0, searched })
  const waiting = form !== "unset" && text.trim() !== "" && !held && !searched
  const written = useDebounced(name, CHECK_NAME_MS)
  const asked = useMemo(() => (written === null || items.includes(written) ? items : [...items, written]), [items, written])
  const blockerOf = useBlockers(part, above, asked)
  const blocker = name && blockerOf(name)
  const help = blocker ? { text: `${blockedBy(blocker)}. ${only ? `Adding ${name} here won't allow it.` : `You don't need to block ${name} here too.`}` } : said
  const forms = {
    unset,
    only: { label: ONLY_THESE, detail: ONLY_THESE_DETAIL },
    except: { label: ALL_EXCEPT_THESE, detail: ALL_EXCEPT_THESE_DETAIL },
  }
  /** Every ID the limit holds, with the entry that alone can give it up. That is undefined for one that has its own entry
   * or the one of its group, which gives way to the names of the others. */
  const holders = useMemo(() => {
    const entries = names.map((name) => ({ name, covers: covering(part, name) }))
    return new Map([...items, ...wholes].flatMap((id) => {
      const by = entries.filter(({ covers }) => covers(id)).map(({ name }) => name)
      return by.length > 0 ? [[id, by.find((name) => name !== id && !wholes.includes(name))] as const] : []
    }))
  }, [part, names, items, wholes])
  const ticked = [...holders.keys()]
  const noted = (entry: Entry): Entry => {
    const holder = holders.get(entry.id)
    if (holder !== undefined) return { ...entry, off: true, note: coveredBy(holder) }
    const blocker = blockerOf(entry.id)
    return blocker ? { ...entry, note: blockedBy(blocker) } : entry
  }

  useEffect(() => { onChange(setOf(form, names), waiting) }, [form, names, waiting])

  const tick = (ids: string[], on: boolean) => {
    setNames(on ? withNames(part, names, ids) : withoutNames(part, names, ids, items))
    setSearched(true)
  }
  const add = () => {
    if (name === null) return
    if (!items.includes(name)) setFirst([name, ...first])
    setNames(withNames(part, names, [name]))
    setText("")
  }
  /** The dialog opens on the radios, where an Enter that is still held down would save it unseen. */
  const saveNothing = (event: KeyboardEvent) => { if (event.key === "Enter") event.preventDefault() }

  return (
    <div className="flex min-h-0 shrink! flex-col gap-3" data-testid="set-editor">
      <div role="radiogroup" aria-label={partTitle(part)} onKeyDown={saveNothing} className="flex flex-col gap-1.5">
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
        <EntryField
          label={known.length > 0 ? (websites ? SEARCH_OR_PASTE : SEARCH_OR_TYPE) : websites ? PASTE_OR_TYPE : TYPE_A_NAME}
          value={text}
          onChange={(next) => { setText(next); setSearched(false); setLink((link) => next === link ? link : null) }}
          lists={lists.map(({ title, entries, members, whole }) => ({
            title,
            entries: entries.map(noted),
            members: members?.map(noted),
            whole: whole !== undefined && holders.get(whole) === undefined ? whole : undefined,
          }))}
          status={status}
          ticked={ticked}
          pick={({ id }) => tick([id], !ticked.includes(id))}
          pickAll={tick}
          said={problem !== null && text === "" ? { text: problem, wrong: true } : help}
          own={name === null ? null : add}
          link={websites ? (pasted) => {
            const site = siteOfLink(pasted)
            setLink(site)
            return site
          } : undefined}
          none={websites ? NOTHING_OPENED : NOTHING_KNOWN}
          testId="set-filter"
        />
      )}
    </div>
  )
}
