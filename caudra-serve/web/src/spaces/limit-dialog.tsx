import { useContext, useEffect, useId, useState, type ComponentType } from "react"
import { PlusIcon, XIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Field } from "#web/env/env-sections"
import { problemAt, ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { useSaidSaved } from "#web/spaces/saved"
import { SetEditor, type Choices } from "#web/spaces/set-editor"
import type { SpacesView, SpaceView } from "@/spaces/api"
import { choicesFor } from "@/spaces/choices"
import { inherited, partOf, withPart, type Part, type PartValues, type SetPart } from "@/spaces/model"
import { periodSchema, type BlockedCall, type Budget, type Period } from "@/spaces/refusal"
import {
  ADD_PATTERN,
  countText,
  IN_DOLLARS,
  IN_TOKENS,
  limitsSaved,
  LIST_FAILED,
  NO_BUDGET_HERE,
  NO_LIMIT,
  NOT_DOLLARS,
  NOT_TOKENS,
  OFFLINE_SPENDING,
  partInSpace,
  partTitle,
  PATTERN,
  PATTERN_EXAMPLE,
  PATTERNS_WORK,
  PER,
  PERIOD_NAMES,
  quietText,
  REMOVE_PATTERN,
  SAME_AS_ABOVE,
  SAVE,
  setBy,
  SLIGHTLY_OVER,
  spellingText,
  TOOL,
} from "@/spaces/text"
import { remoteMachines, StoreContext, useApp } from "@/store"

const SHELL = "shell"
/** The choice of no effort, which no effort is called. */
const UNSET = "unset"
const TARGET = "pointer-coarse:min-h-11"
const DIGIT_SEPARATORS = /[,\s]/g
const DEFAULT_PERIOD: Period = "month"

interface EditorProps<P extends Part> {
  part: P
  /** Undefined for a space that sets nothing itself. */
  value: PartValues[P] | undefined
  /** Takes null for what is no value yet, such as a budget with a letter in it. */
  onChange: (value: PartValues[P] | undefined | null) => void
  /** What setting nothing means here. */
  unset: { label: string; detail?: string }
  problem: string | null
}

function useChoices(part: Part): Choices {
  const store = useContext(StoreContext)!
  const [choices, setChoices] = useState<Choices>("reading")
  useEffect(() => {
    let current = true
    choicesFor(part, store.getState).then(
      (read) => { if (current) setChoices(read) },
      () => { if (current) setChoices("failed") },
    )
    return () => { current = false }
  }, [store, part])
  return choices
}

const namesOf = (choices: Choices) => (Array.isArray(choices) ? choices.flatMap(({ names }) => names) : [])

function SetPartEditor({ part, ...props }: EditorProps<SetPart>) {
  return <SetEditor label={partTitle(part)} groups={useChoices(part)} spelling={spellingText(part)} {...props} />
}

function BlockedEditor({ part, value = [], onChange, problem }: EditorProps<"blocked">) {
  const choices = useChoices(part)
  const [rows, setRows] = useState<BlockedCall[]>(value.length > 0 ? value : [{ tool: SHELL, scope: "" }])
  const [added, setAdded] = useState(false)
  const tools = [...new Set([SHELL, ...rows.map(({ tool }) => tool), ...namesOf(choices)])]
  const change = (next: BlockedCall[]) => {
    const written = next.filter(({ scope }) => scope.trim() !== "")
    setRows(next)
    onChange(written.length > 0 ? written : undefined)
  }
  const add = () => {
    setAdded(true)
    setRows([...rows, { tool: SHELL, scope: "" }])
  }
  const edit = (index: number, call: Partial<BlockedCall>) => change(rows.map((row, at) => (at === index ? { ...row, ...call } : row)))
  return (
    <div className="flex flex-col gap-3">
      <p className="text-xs text-muted-foreground">{PATTERNS_WORK}</p>
      {choices === "failed" && <Notice tone="warning">{LIST_FAILED}</Notice>}
      {rows.length > 0 && (
        <ul className="flex flex-col gap-2 max-sm:gap-4">
          {rows.map(({ tool, scope }, index) => (
            <li key={index} className="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-2 sm:grid-cols-[10rem_minmax(0,1fr)_auto]" data-testid="blocked-row">
              <Select value={tool} onValueChange={(next) => edit(index, { tool: next })}>
                <SelectTrigger aria-label={TOOL} className={`w-full ${TARGET}`}><SelectValue /></SelectTrigger>
                <SelectContent>
                  {tools.map((name) => <SelectItem key={name} value={name} className={TARGET}>{name}</SelectItem>)}
                </SelectContent>
              </Select>
              <Input
                aria-label={PATTERN}
                autoFocus={added}
                value={scope}
                placeholder={PATTERN_EXAMPLE}
                autoComplete="off"
                autoCapitalize="none"
                spellCheck={false}
                onChange={(event) => edit(index, { scope: event.target.value })}
                className={`font-mono max-sm:order-last max-sm:col-span-2 ${TARGET}`}
                data-testid="blocked-pattern"
              />
              <Button type="button" variant="ghost" size="icon-sm" className="pointer-coarse:size-11" aria-label={REMOVE_PATTERN} title={REMOVE_PATTERN} onClick={() => change(rows.toSpliced(index, 1))} data-testid="blocked-remove">
                <XIcon />
              </Button>
            </li>
          ))}
        </ul>
      )}
      {problem !== null && <p role="alert" className="text-xs text-destructive">{problem}</p>}
      <Button type="button" variant="outline" size="sm" className={`self-start ${TARGET}`} onClick={add} data-testid="blocked-add">
        <PlusIcon aria-hidden />
        {ADD_PATTERN}
      </Button>
    </div>
  )
}

function EffortEditor({ part, value, onChange, unset, problem }: EditorProps<"effort">) {
  const id = useId()
  const choices = useChoices(part)
  const efforts = [...new Set([...namesOf(choices), ...(value === undefined ? [] : [value])])]
  return (
    <>
      <Field id={id} label={partTitle(part)} hint={unset.detail} problem={problem}>
        <Select value={value ?? UNSET} onValueChange={(next) => onChange(next === UNSET ? undefined : next)}>
          <SelectTrigger id={id} className={`w-full ${TARGET}`} data-testid="effort"><SelectValue /></SelectTrigger>
          <SelectContent>
            <SelectItem value={UNSET} className={TARGET}>{unset.label}</SelectItem>
            {efforts.map((effort) => <SelectItem key={effort} value={effort} className={TARGET}>{effort}</SelectItem>)}
          </SelectContent>
        </Select>
      </Field>
      {choices === "failed" && <Notice tone="warning">{LIST_FAILED}</Notice>}
    </>
  )
}

/** The amount `text` writes, undefined for an empty field and null for one that holds no amount of zero or more. */
function amountIn(text: string, whole: boolean): number | undefined | null {
  const written = text.trim()
  if (written === "") return undefined
  const amount = Number(whole ? written.replace(DIGIT_SEPARATORS, "") : written)
  return amount >= 0 && (whole ? Number.isSafeInteger(amount) : Number.isFinite(amount)) ? amount : null
}

function BudgetEditor({ value, onChange, problem }: EditorProps<"budget">) {
  const id = useId()
  const linked = useApp((state) => remoteMachines(state).length > 0)
  const [draft, setDraft] = useState({ usd: String(value?.usd ?? ""), tokens: value?.tokens === undefined ? "" : countText(value.tokens), per: value?.per ?? DEFAULT_PERIOD })
  const read = ({ usd, tokens }: typeof draft) => ({ usd: amountIn(usd, false), tokens: amountIn(tokens, true) })
  const change = (next: Partial<typeof draft>) => {
    const edited = { ...draft, ...next }
    const { usd, tokens } = read(edited)
    setDraft(edited)
    onChange(usd === null || tokens === null ? null : usd === undefined && tokens === undefined ? undefined : { usd, tokens, per: edited.per })
  }
  const { usd, tokens } = read(draft)
  return (
    <div className="flex flex-col gap-3">
      <div className="grid items-start gap-3 sm:grid-cols-3">
        <Field id={`${id}-usd`} label={IN_DOLLARS} problem={usd === null ? NOT_DOLLARS : null}>
          <Input id={`${id}-usd`} inputMode="decimal" autoComplete="off" value={draft.usd} aria-invalid={usd === null} aria-describedby={`${id}-usd-hint`} onChange={(event) => change({ usd: event.target.value })} className={TARGET} data-testid="budget-usd" />
        </Field>
        <Field id={`${id}-tokens`} label={IN_TOKENS} problem={tokens === null ? NOT_TOKENS : null}>
          <Input id={`${id}-tokens`} inputMode="numeric" autoComplete="off" value={draft.tokens} aria-invalid={tokens === null} aria-describedby={`${id}-tokens-hint`} onChange={(event) => change({ tokens: event.target.value })} className={TARGET} data-testid="budget-tokens" />
        </Field>
        <Field id={`${id}-per`} label={PER} problem={null}>
          <Select value={draft.per} onValueChange={(per) => change({ per: per as Budget["per"] })}>
            <SelectTrigger id={`${id}-per`} className={`w-full ${TARGET}`} data-testid="budget-per"><SelectValue /></SelectTrigger>
            <SelectContent>
              {periodSchema.options.map((period) => <SelectItem key={period} value={period} className={TARGET}>{PERIOD_NAMES[period]}</SelectItem>)}
            </SelectContent>
          </Select>
        </Field>
      </div>
      {problem !== null && <p role="alert" className="text-xs text-destructive">{problem}</p>}
      <p className="text-xs text-muted-foreground">{NO_BUDGET_HERE}</p>
      <p className="text-xs text-muted-foreground">{linked ? OFFLINE_SPENDING : SLIGHTLY_OVER}</p>
    </div>
  )
}

const EDITORS: { [P in Exclude<Part, SetPart>]: ComponentType<EditorProps<P>> } = { blocked: BlockedEditor, effort: EffortEditor, budget: BudgetEditor }

/** Changes one part of the limits of `space`, and shows first which open sessions lose something by it. */
export function LimitDialog({ view, space, part, close }: { view: SpacesView; space: SpaceView; part: Part; close: () => void }) {
  const said = useSaidSaved()
  const own = partOf(space.limits, part)
  const [draft, setDraft] = useState<PartValues[Part] | undefined | null>(own)
  const unchanged = draft === null || JSON.stringify(draft) === JSON.stringify(own)
  const review = useReviewedEdit(
    unchanged ? null : { kind: "change", id: space.id, patch: { limits: withPart(space.limits, part, draft) } },
    ({ change }) => {
      said(limitsSaved(space.name), change)
      close()
    },
    own,
  )
  const field = `limits.${part}`
  const around = inherited(view, space.id, part).map((outer) => setBy(outer.space, outer.value))
  const unset = space.parent === null ? { label: NO_LIMIT } : { label: SAME_AS_ABOVE, detail: around.join(" · ") || undefined }
  const Editor = (Object.hasOwn(EDITORS, part) ? EDITORS[part as keyof typeof EDITORS] : SetPartEditor) as ComponentType<EditorProps<Part>>
  return (
    <ReviewedDialog title={partInSpace(part, space.name)} action={SAVE} review={review} quiet={quietText(part)} fields={[field]} fill close={close} testId="space-limit">
      <Editor part={part} value={draft ?? undefined} onChange={setDraft} unset={unset} problem={problemAt(review, field)} />
    </ReviewedDialog>
  )
}
