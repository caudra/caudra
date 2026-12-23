import { useId, useState, type FormEvent } from "react"
import { ChevronRightIcon, LoaderCircleIcon } from "lucide-react"

import { computerRefusal, type ComputerRefusal } from "@/computers/api"
import type { FundingView, ModelAccess, ModelChoice } from "@/computers/node-api"
import {
  ACCESS_ENDS_TURNS, accessDraft, accessOf, choiceDetail, choiceKey, CONCURRENT_LIMIT, COST_LIMIT, DAILY_LIMITS, FROM_GUEST, FROM_GUEST_DETAIL, FROM_HUB, FROM_HUB_DETAIL,
  KEEP_INSIDE, KEEP_INSIDE_DETAIL, KEEP_ON_HUB, KEEP_ON_HUB_DETAIL, KEEPING, limitProblems, LOADING_SESSIONS, MAX_MODELS, MODEL_ACCESS, MODEL_ACCESS_DETAIL, MODELS, MORE_LIMITS,
  NO_CHOICES, REMOVE_ACCESS, REQUEST_LIMIT, SAVE_ACCESS, TOKEN_LIMIT, TURN_LIMITS, WHO_STARTS, type AccessDraft, type LimitProblems, type QuotaDraft, type QuotaField,
} from "@/computers/sessions"
import { useModelChoices } from "@/headless/use-computer-node"
import { useApp } from "@/store"
import { ServerText } from "#web/components/server-text"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Checkbox } from "#web/components/ui/checkbox"
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "#web/components/ui/collapsible"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Field } from "#web/env/env-sections"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { CANCEL } from "./create-dialog"
import { ChoiceCards, refusalText } from "./template-dialogs"

const TALL = "pointer-coarse:min-h-11"
const MORE_FIELDS: readonly [QuotaField, string][] = [["tokens", TOKEN_LIMIT], ["attempts", REQUEST_LIMIT], ["concurrent", CONCURRENT_LIMIT]]
const PERIODS = [["parent", TURN_LIMITS], ["daily", DAILY_LIMITS]] as const

interface Props {
  funding: FundingView
  close: () => void
  /** Hears that the hub saved what the person allowed. */
  saved: () => void
}

/** Chooses the models a computer's sessions may use, what they may cost, who may start a turn and where transcripts are
 * kept. */
export function ModelAccessDialog({ funding, close, saved }: Props) {
  const returnFocus = useFocusReturn(true)
  const { choices, error } = useModelChoices()
  return (
    <Dialog open onOpenChange={(open) => { if (!open) close() }}>
      <DialogContent onCloseAutoFocus={returnFocus} className="sm:max-w-xl" data-testid="computer-models-dialog">
        <DialogHeader>
          <DialogTitle>{MODEL_ACCESS}</DialogTitle>
          <DialogDescription>{MODEL_ACCESS_DETAIL}</DialogDescription>
        </DialogHeader>
        {choices === null ? (
          <DialogBody>
            {error ? <Notice tone="danger" role="alert"><ServerText message={refusalText(error)} /></Notice> : <p role="status" className="text-sm text-muted-foreground">{LOADING_SESSIONS}</p>}
          </DialogBody>
        ) : (
          <AccessForm funding={funding} choices={choices} close={close} saved={saved} />
        )}
      </DialogContent>
    </Dialog>
  )
}

function AccessForm({ funding, choices, close, saved }: Props & { choices: ModelChoice[] }) {
  const api = useApp((state) => state.computerNodeApi)
  const [draft, setDraft] = useState<AccessDraft>(() => accessDraft(funding, choices))
  const [busy, setBusy] = useState(false)
  const [refusal, setRefusal] = useState<ComputerRefusal | null>(null)
  const id = useId()
  const problems = limitProblems(draft)
  const access = accessOf(draft, choices, funding.access)
  const change = (part: Partial<AccessDraft>) => setDraft((before) => ({ ...before, ...part }))
  const choose = (key: string, on: boolean) => {
    const chosen = new Set(draft.chosen)
    if (on) chosen.add(key)
    else chosen.delete(key)
    change({ chosen })
  }
  const save = async (next: ModelAccess | null) => {
    setBusy(true)
    setRefusal(null)
    try {
      await api.setFunding(funding.review, next)
      saved()
      close()
    } catch (error) {
      setRefusal(computerRefusal(error))
      setBusy(false)
    }
  }
  const submit = (event: FormEvent) => {
    event.preventDefault()
    if (access !== null && !busy) void save(access)
  }
  return (
    <DialogForm onSubmit={submit} noValidate>
      <DialogBody className="flex flex-col gap-4">
        {choices.length === 0 ? (
          <Notice tone="warning" data-testid="computer-models-none">{NO_CHOICES}</Notice>
        ) : (
          <fieldset className="flex flex-col gap-2" disabled={busy}>
            <legend className="mb-1 text-sm font-medium">{MODELS}</legend>
            {choices.map((choice) => {
              const key = choiceKey(choice)
              const chosen = draft.chosen.has(key)
              return (
                <label key={key} className="flex min-h-11 items-start gap-2 rounded-lg border p-2.5 text-sm has-data-[state=checked]:border-primary has-data-[state=checked]:bg-primary/5" data-testid="computer-model" data-model={choice.model}>
                  <Checkbox checked={chosen} disabled={!chosen && draft.chosen.size >= MAX_MODELS} onCheckedChange={(on) => choose(key, on === true)} className="mt-0.5" />
                  <span className="flex min-w-0 flex-col gap-0.5">
                    <span className="font-medium break-all">{choice.model}</span>
                    <span className="text-xs text-muted-foreground">{choiceDetail(choice)}</span>
                  </span>
                </label>
              )
            })}
          </fieldset>
        )}
        <div className="grid gap-3 sm:grid-cols-2">
          {PERIODS.map(([period, title]) => (
            <LimitField key={period} id={`${id}-${period}-cost`} label={`${title}: ${COST_LIMIT}`} field="cost" draft={draft[period]} problems={problems[period]} disabled={busy} change={(quota) => change({ [period]: quota })} />
          ))}
        </div>
        <Collapsible>
          <CollapsibleTrigger asChild>
            <Button type="button" size="sm" variant="ghost" className={`group self-start ${TALL}`} data-testid="computer-more-limits">
              <ChevronRightIcon aria-hidden className="transition-transform group-data-[state=open]:rotate-90 motion-reduce:transition-none" />
              {MORE_LIMITS}
            </Button>
          </CollapsibleTrigger>
          <CollapsibleContent className="grid gap-3 pt-2 sm:grid-cols-2">
            {MORE_FIELDS.flatMap(([field, label]) =>
              PERIODS.map(([period, title]) => (
                <LimitField key={`${period}-${field}`} id={`${id}-${period}-${field}`} label={`${title}: ${label}`} field={field} draft={draft[period]} problems={problems[period]} disabled={busy} change={(quota) => change({ [period]: quota })} />
              )),
            )}
          </CollapsibleContent>
        </Collapsible>
        <ChoiceCards
          label={WHO_STARTS}
          value={draft.initiation}
          choose={(initiation) => change({ initiation })}
          disabled={busy}
          choices={[{ value: "guest", label: FROM_GUEST, detail: FROM_GUEST_DETAIL }, { value: "hub", label: FROM_HUB, detail: FROM_HUB_DETAIL }]}
        />
        <RetentionCards value={draft.retention} choose={(retention) => change({ retention })} disabled={busy} />
        {funding.access && <p className="text-xs text-muted-foreground">{ACCESS_ENDS_TURNS}</p>}
        {refusal && <Notice tone="danger" role="alert" data-testid="computer-models-failed"><ServerText message={refusalText(refusal)} /></Notice>}
      </DialogBody>
      <DialogFooter>
        {funding.access && <Button type="button" variant="ghost" disabled={busy} onClick={() => void save(null)} className={`sm:mr-auto ${TALL}`} data-testid="computer-models-remove">{REMOVE_ACCESS}</Button>}
        <Button type="button" variant="outline" disabled={busy} onClick={close} className={TALL}>{CANCEL}</Button>
        <Button type="submit" disabled={access === null || busy} aria-busy={busy} className={TALL} data-testid="computer-models-save">
          {busy && <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />}
          {SAVE_ACCESS}
        </Button>
      </DialogFooter>
    </DialogForm>
  )
}

/** Where a session's transcript is kept, a choice of its own for each session. */
export function RetentionCards({ value, choose, disabled }: { value: AccessDraft["retention"]; choose: (value: AccessDraft["retention"]) => void; disabled: boolean }) {
  return (
    <ChoiceCards
      label={KEEPING}
      value={value}
      choose={choose}
      disabled={disabled}
      choices={[{ value: "hub", label: KEEP_ON_HUB, detail: KEEP_ON_HUB_DETAIL }, { value: "guest_only", label: KEEP_INSIDE, detail: KEEP_INSIDE_DETAIL }]}
    />
  )
}

function LimitField({ id, label, field, draft, problems, disabled, change }: { id: string; label: string; field: QuotaField; draft: QuotaDraft; problems: LimitProblems["parent"]; disabled: boolean; change: (draft: QuotaDraft) => void }) {
  const problem = problems[field] ?? null
  return (
    <Field id={id} label={label} problem={problem}>
      <Input
        id={id}
        inputMode={field === "cost" ? "decimal" : "numeric"}
        value={draft[field]}
        disabled={disabled}
        aria-invalid={problem !== null}
        aria-describedby={problem === null ? undefined : `${id}-hint`}
        onChange={(event) => change({ ...draft, [field]: event.target.value })}
      />
    </Field>
  )
}
