import { useEffect, useId, useMemo, useState, type KeyboardEvent, type ReactNode } from "react"

import { useDebounced } from "#web/hooks/use-debounced"
import { useAutoFocus } from "#web/lib/soft-keyboard"
import { entriesIn, useActivity, useBlockers, useLists } from "#web/spaces/entries"
import { EntryField, type Entry, type Said } from "#web/spaces/entry-field"
import { sayWebsite, siteOfLink } from "#web/spaces/website-entry"
import type { ItemSet, SetPart, SpaceId } from "@/spaces/api"
import { namesIn } from "@/spaces/model"
import { ALL_EXCEPT_THESE, ALL_EXCEPT_THESE_DETAIL, blockedBy, FILTER_OR_TYPE, ONLY_THESE, ONLY_THESE_DETAIL, partTitle, spellingText, TYPE_A_NAME } from "@/spaces/text"

const FORMS = ["unset", "only", "except"] as const
type Form = (typeof FORMS)[number]
const WEBSITE = "Website"
const WEBSITE_EXAMPLE = "github.com, or a link to it"
const NOTHING_OPENED = "No website was opened here yet. Paste a link or type one."
const NOTHING_KNOWN = "Nothing to choose from yet. Type a name."
const CHECK_NAME_MS = 300

const setOf = (form: Form, names: string[]): ItemSet | undefined => (form === "unset" ? undefined : form === "only" ? { only: names } : { except: names })

/** What the field says of a name, and the name it adds, null while it cannot add it. `held` says that the list has it already. */
function sayName(text: string, { only, names, known, spelling }: { only: boolean; names: string[]; known: Entry[]; spelling: string | undefined }): { said: Said; name: string | null; held?: boolean } {
  const name = text.trim()
  const lower = name.toLowerCase()
  if (name === "") return { said: { text: names.length > 0 ? (spelling ?? "Tick a name to add it, or tick it again to leave it out.") : only ? "Nothing is picked yet, so agents here could use none of them." : "Nothing is picked yet, so this blocks none of them." }, name: null }
  if (names.includes(name)) return { said: { text: `${name} is in the list already.` }, name: null, held: true }
  if (known.some(({ id }) => id === name)) return { said: { text: `${name} is not picked yet.` }, name }
  const right = known.find((entry) => entry.id.toLowerCase() === lower || entry.name?.toLowerCase() === lower)
  if (right) return { said: { text: "A limit needs the exact ID.", wrong: true, fixes: [{ label: `Use ${right.id}`, take: right.id }] }, name: null }
  if (known.some((entry) => entry.id.toLowerCase().includes(lower) || entry.name?.toLowerCase().includes(lower))) return { said: { text: "Pick one below, or add the name as you wrote it." }, name }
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
  const { lists, status } = useLists(part, useActivity(space))
  const [form, setForm] = useState<Form>(value === undefined ? "unset" : "only" in value ? "only" : "except")
  const [names, setNames] = useState(() => (value ? namesIn(value) : []))
  const [first, setFirst] = useState(names)
  const [text, setText] = useState("")
  const [link, setLink] = useState<string | null>(null)
  const websites = part === "websites"
  const known = useMemo(() => entriesIn(lists), [lists])
  const only = form === "only"
  const { said, name, held = false } = websites
    ? sayWebsite(text, { only, names, known: known.map((entry) => entry.id), link })
    : sayName(text, { only, names, known, spelling: spellingText(part) })
  const waiting = form !== "unset" && text.trim() !== "" && !held
  const written = useDebounced(name, CHECK_NAME_MS)
  const items = useMemo(() => [...new Set([...first, ...known.map((entry) => entry.id), ...(written ? [written] : [])])], [first, known, written])
  const blockerOf = useBlockers(part, above, items)
  const blocker = name && blockerOf(name)
  const help = blocker ? { text: `${blockedBy(blocker)}. ${only ? `Adding ${name} here won't allow it.` : `You don't need to block ${name} here too.`}` } : said
  const forms = {
    unset,
    only: { label: ONLY_THESE, detail: ONLY_THESE_DETAIL },
    except: { label: ALL_EXCEPT_THESE, detail: ALL_EXCEPT_THESE_DETAIL },
  }
  const noted = (entry: Entry): Entry => {
    const blocker = blockerOf(entry.id)
    return blocker ? { ...entry, note: blockedBy(blocker) } : entry
  }
  const shown = [
    { title: "", entries: first.map((name) => noted(known.find((entry) => entry.id === name) ?? { id: name })) },
    ...lists.map(({ title, entries }) => ({ title, entries: entries.filter((entry) => !first.includes(entry.id)).map(noted) })),
  ]

  useEffect(() => { onChange(setOf(form, names), waiting) }, [form, names, waiting])

  const toggle = (name: string) => setNames(names.includes(name) ? names.filter((known) => known !== name) : [...names, name].sort())
  const add = () => {
    if (name === null) return
    if (!known.some((entry) => entry.id === name) && !first.includes(name)) setFirst([name, ...first])
    toggle(name)
    setText("")
  }
  /** The dialog opens on the radios, where an Enter that is still held down would save it unseen. */
  const saveNothing = (event: KeyboardEvent) => { if (event.key === "Enter") event.preventDefault() }

  return (
    <div className="flex flex-col gap-3" data-testid="set-editor">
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
          label={websites ? WEBSITE : known.length > 0 ? FILTER_OR_TYPE : TYPE_A_NAME}
          placeholder={websites ? WEBSITE_EXAMPLE : undefined}
          value={text}
          onChange={(next) => { setText(next); setLink((link) => next === link ? link : null) }}
          lists={shown}
          status={status}
          ticked={names}
          pick={(entry) => { toggle(entry.id); setText("") }}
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
