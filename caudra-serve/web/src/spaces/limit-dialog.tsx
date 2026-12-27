import { useContext, useEffect, useId, useState, type ComponentType, type ReactNode } from "react"
import { PlusIcon, XIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Field } from "#web/env/env-sections"
import { BudgetFields } from "#web/spaces/budget-fields"
import { Option } from "#web/spaces/parts"
import { problemAt, ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { useSaidSaved } from "#web/spaces/saved"
import { SetEditor, type Choices } from "#web/spaces/set-editor"
import type { SetPart, SpacesView, SpaceView } from "@/spaces/api"
import { choicesFor } from "@/spaces/choices"
import { inherited, mayHoldComputer, partOf, SHELL, withPart, type Part, type PartValues } from "@/spaces/model"
import type { BlockedCall } from "@/spaces/refusal"
import {
  ADD_PATTERN,
  INSIDE_COMPUTERS,
  LIMITS_ONLY_TOOLS,
  limitsSaved,
  LIST_FAILED,
  NO_LIMIT,
  OFFLINE_SPENDING,
  partInSpace,
  partTitle,
  PATTERN,
  PATTERN_EXAMPLE,
  PATTERNS_WORK,
  quietText,
  REMOVE_PATTERN,
  SAME_AS_ABOVE,
  SAVE,
  setBy,
  SHELL_GETS_AROUND,
  SLIGHTLY_OVER,
  spellingText,
  STOP_ASKING,
  stopAskingDetail,
  suggestedTools,
  TOOL,
} from "@/spaces/text"
import { remoteMachines, StoreContext, useApp } from "@/store"

/** The choice of no effort, which no effort is called. */
const UNSET = "unset"
const TARGET = "pointer-coarse:min-h-11"

interface EditorProps<P extends Part> {
  part: P
  /** Undefined for a space that sets nothing itself. */
  value: PartValues[P] | undefined
  /** `unfinished` says that what the user wrote is no value yet, such as a budget with a letter in it. */
  onChange: (value: PartValues[P] | undefined, unfinished?: boolean) => void
  /** What setting nothing means here. */
  unset: { label: string; detail?: string }
  problem: string | null
  /** The names to show before all others. */
  offer?: string[]
  /** What to say of them. */
  children?: ReactNode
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

function SetPartEditor({ part, offer = [], ...props }: EditorProps<SetPart>) {
  const choices = useChoices(part)
  const others = Array.isArray(choices) ? choices.map(({ group, names }) => ({ group, names: names.filter((name) => !offer.includes(name)) })) : choices
  return <SetEditor label={partTitle(part)} groups={others} spelling={spellingText(part)} {...props} />
}

function BlockedEditor({ part, value = [], onChange, problem }: EditorProps<"blocked">) {
  const choices = useChoices(part)
  const [rows, setRows] = useState<BlockedCall[]>(value.length > 0 ? value : [{ tool: SHELL, scope: "" }])
  const [added, setAdded] = useState(false)
  const tools = [...new Set([SHELL, ...rows.map(({ tool }) => tool), ...namesOf(choices)])]
  const change = (next: BlockedCall[]) => {
    const written = next.map(({ tool, scope }) => ({ tool, scope: scope.trim() })).filter(({ scope }) => scope !== "")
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

function BudgetEditor({ value, onChange, problem }: EditorProps<"budget">) {
  const linked = useApp((state) => remoteMachines(state).length > 0)
  return (
    <div className="flex flex-col gap-3">
      <BudgetFields value={value} onChange={(budget) => onChange(budget ?? undefined, budget === null)} problem={problem} />
      <p className="text-xs text-muted-foreground">{linked ? OFFLINE_SPENDING : SLIGHTLY_OVER}</p>
    </div>
  )
}

const EDITORS: { [P in Exclude<Part, SetPart>]: ComponentType<EditorProps<P>> } = { blocked: BlockedEditor, effort: EffortEditor, budget: BudgetEditor }

/** Changes one part of the limits of `space`, and shows first which open sessions lose something by it. `offer` holds the
 * names to propose as the only ones of `part`, and lets new sessions use them without asking. */
export function LimitDialog({ view, space, part, offer, close }: { view: SpacesView; space: SpaceView; part: Part; offer?: string[]; close: () => void }) {
  const said = useSaidSaved()
  const computers = useApp((state) => mayHoldComputer(view, space.id, state))
  const own = partOf(space.limits, part)
  const [{ value, unfinished }, setDraft] = useState<{ value: PartValues[Part] | undefined; unfinished?: boolean }>({ value: offer ? { only: offer } : own })
  const [stopAsking, setStopAsking] = useState(false)
  const unchanged = unfinished || JSON.stringify(value) === JSON.stringify(own)
  // What an offer would allow, null once another choice than "Only these" is made.
  const offered = offer && typeof value === "object" && "only" in value ? value.only : null
  const review = useReviewedEdit(
    unchanged ? null : { kind: "change", id: space.id, patch: { limits: withPart(space.limits, part, value), ...(offered && stopAsking && { default_mode: "yolo" }) } },
    ({ change }) => said(limitsSaved(space.name), change),
    close,
    own,
  )
  const field = `limits.${part}`
  const around = inherited(view, space.id, part).map((outer) => setBy(outer.space, outer.value))
  const unset = space.parent === null ? { label: NO_LIMIT } : { label: SAME_AS_ABOVE, detail: around.join(" · ") || undefined }
  const Editor = (Object.hasOwn(EDITORS, part) ? EDITORS[part as keyof typeof EDITORS] : SetPartEditor) as ComponentType<EditorProps<Part>>
  return (
    <ReviewedDialog
      title={partInSpace(part, space.name)}
      action={SAVE}
      review={review}
      quiet={quietText(part)}
      fields={[field]}
      fill
      below={offered && (
        <>
          {offered.includes(SHELL) && <Notice tone="warning" data-testid="space-offer-shell">{SHELL_GETS_AROUND}</Notice>}
          <Option label={STOP_ASKING} detail={stopAskingDetail(space.name)} on={stopAsking} turn={setStopAsking} testId="space-stop-asking" />
        </>
      )}
      close={close}
      testId="space-limit"
    >
      <Editor part={part} value={value} onChange={(value, unfinished) => setDraft({ value, unfinished })} unset={unset} problem={problemAt(review, field)} offer={offer}>
        {offer && offered && (
          <div className="flex flex-col gap-1 text-xs text-muted-foreground" data-testid="space-offer-notes">
            <p>{suggestedTools(offer.length)}</p>
            <p>{LIMITS_ONLY_TOOLS}</p>
            {computers && <p>{INSIDE_COMPUTERS}</p>}
          </div>
        )}
      </Editor>
    </ReviewedDialog>
  )
}
