import { useContext, useEffect, useId, useState } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Field } from "#web/env/env-sections"
import { BudgetFields } from "#web/spaces/budget-fields"
import { CommandsEditor } from "#web/spaces/commands-editor"
import { FilesEditor } from "#web/spaces/files-editor"
import { Option } from "#web/spaces/parts"
import { problemAt, ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { useSaidSaved } from "#web/spaces/saved"
import { SetEditor } from "#web/spaces/set-editor"
import type { ItemSet, SetPart, SpacesView, SpaceView } from "@/spaces/api"
import { choicesFor } from "@/spaces/choices"
import { divided, inherited, mayHoldComputer, partOf, SHELL, withPart, type Commands, type Part, type PartChange } from "@/spaces/model"
import {
  everywhereDetail,
  INSIDE_COMPUTERS,
  LIMITS_ONLY_TOOLS,
  limitsSaved,
  LIST_FAILED,
  NO_LIMIT,
  OFFLINE_SPENDING,
  partInSpace,
  partTitle,
  quietText,
  SAME_AS_ABOVE,
  SAVE,
  setBy,
  SHELL_GETS_AROUND,
  SLIGHTLY_OVER,
  STOP_ASKING,
  stopAskingDetail,
  suggestedTools,
} from "@/spaces/text"
import { remoteMachines, StoreContext, useApp } from "@/store"

/** The choice of no effort, which no effort is called. */
const UNSET = "unset"
const TARGET = "pointer-coarse:min-h-11"
const OVER_BUDGET = "Replies already in progress can finish, so spending can go a little over budget."
const SAVED = "Saved the limits."

/** The names of `part` that this machine knows, null while they cannot be read. */
function useNames(part: Part | null): string[] | null {
  const store = useContext(StoreContext)!
  const [names, setNames] = useState<string[] | null>([])
  useEffect(() => {
    if (part === null) return
    let current = true
    choicesFor(part, store.getState).then(
      (groups) => { if (current) setNames(groups.flatMap((group) => group.names)) },
      () => { if (current) setNames(null) },
    )
    return () => { current = false }
  }, [store, part])
  return names
}

function EffortEditor({ value, onChange, unset, problem }: { value: string | undefined; onChange: (value: string | undefined) => void; unset: { label: string; detail?: string }; problem: string | null }) {
  const id = useId()
  const names = useNames("effort")
  const efforts = [...new Set([...(names ?? []), ...(value === undefined ? [] : [value])])]
  return (
    <>
      <Field id={id} label={partTitle("effort")} hint={unset.detail} problem={problem}>
        <Select value={value ?? UNSET} onValueChange={(next) => onChange(next === UNSET ? undefined : next)}>
          <SelectTrigger id={id} className={`w-full ${TARGET}`} data-testid="effort"><SelectValue /></SelectTrigger>
          <SelectContent>
            <SelectItem value={UNSET} className={TARGET}>{unset.label}</SelectItem>
            {efforts.map((effort) => <SelectItem key={effort} value={effort} className={TARGET}>{effort}</SelectItem>)}
          </SelectContent>
        </Select>
      </Field>
      {names === null && <Notice tone="warning">{LIST_FAILED}</Notice>}
    </>
  )
}

/** Changes one part of the limits of `space`, and shows first which open sessions lose something by it. `offer` holds the
 * names to propose as the only ones of `part`, and lets new sessions use them without asking. */
export function LimitDialog({ view, space, part, offer, close }: { view: SpacesView; space: SpaceView; part: Part; offer?: string[]; close: () => void }) {
  const said = useSaidSaved()
  const several = divided(view)
  const computers = useApp((state) => mayHoldComputer(view, space.id, state))
  const linked = useApp((state) => remoteMachines(state).length > 0)
  const tools = useNames(part === "commands" ? part : null)
  const own = partOf(space.limits, part)
  // Of the commands only what is changed here, so that one blocked elsewhere meanwhile stays blocked.
  const [{ value, unfinished }, setDraft] = useState<{ value: PartChange<Part> | undefined; unfinished?: boolean }>({ value: offer ? { only: offer } : part === "commands" ? {} : own })
  const limits = withPart(space.limits, part, value)
  const [stopAsking, setStopAsking] = useState(false)
  /** A name still in its field changes nothing about what is picked, while a budget without a number is none to review. */
  const nothing = JSON.stringify(partOf(limits, part)) === JSON.stringify(own) || (unfinished && part === "budget")
  // What an offer would allow, null once another choice than "Only these" is made.
  const offered = offer && typeof value === "object" && "only" in value ? value.only : null
  const review = useReviewedEdit(
    nothing ? null : { kind: "change", id: space.id, patch: { limits, ...(offered && stopAsking && { default_mode: "yolo" }) } },
    ({ change }) => said(several ? limitsSaved(space.name) : SAVED, change),
    close,
    own,
  )
  // Of the limits that decide about commands, the server can refuse only the calls that are blocked one by one.
  const field = `limits.${part === "commands" ? "blocked" : part}`
  const problem = problemAt(review, field)
  const around = inherited(view, space.id, part)
  const unset = space.parent === null ? { label: NO_LIMIT } : { label: SAME_AS_ABOVE, detail: around.map((outer) => setBy(outer.space, outer.value)).join(" · ") || undefined }
  const change = (value: PartChange<Part> | undefined, unfinished?: boolean) => setDraft({ value, unfinished })

  const editor = () => {
    if (part === "effort") return <EffortEditor value={value as string | undefined} onChange={change} unset={unset} problem={problem} />
    if (part === "budget") {
      return (
        <>
          <BudgetFields value={space.limits.budget} onChange={(budget) => change(budget ?? undefined, budget === null)} problem={problem} of={{ view, space }} />
          <p className="text-xs text-muted-foreground">{linked ? OFFLINE_SPENDING : several ? SLIGHTLY_OVER : OVER_BUDGET}</p>
        </>
      )
    }
    if (part === "changes_only_in_projects") {
      return (
        <FilesEditor
          view={view}
          space={space}
          limited={value === true}
          onChange={change}
          unset={around.length > 0 ? unset : { label: NO_LIMIT, detail: everywhereDetail(several) }}
        />
      )
    }
    if (part === "commands") {
      const before = partOf(space.limits, part)
      return (
        <CommandsEditor
          view={view}
          space={space}
          tools={[...new Set([SHELL, ...(before?.blocked ?? []).map(({ tool }) => tool), ...(tools ?? [])])]}
          value={partOf(limits, part)}
          onChange={(next, unfinished) => change({ ...(value as Partial<Commands>), ...next }, unfinished)}
          unset={unset}
          around={inherited(view, space.id, part)}
          problem={problem}
        />
      )
    }
    return (
      <SetEditor
        part={part as SetPart}
        space={space.id}
        value={value as ItemSet | undefined}
        onChange={change}
        unset={unset}
        above={around.length > 0 ? space.parent : null}
        problem={problem}
      >
        {offer && offered && (
          <div className="flex flex-col gap-1 text-xs text-muted-foreground" data-testid="space-offer-notes">
            <p>{suggestedTools(offer.length)}</p>
            <p>{LIMITS_ONLY_TOOLS}</p>
            {computers && <p>{INSIDE_COMPUTERS}</p>}
          </div>
        )}
      </SetEditor>
    )
  }

  return (
    <ReviewedDialog
      title={several ? partInSpace(part, space.name) : partTitle(part)}
      action={SAVE}
      review={{ ...review, ready: review.ready && !unfinished }}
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
      {editor()}
    </ReviewedDialog>
  )
}
