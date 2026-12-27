import { useId, useState, type ReactNode } from "react"

import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Field } from "#web/env/env-sections"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"
import { budgetsNear, money, readDollars, readTokens, sayBudget, spentWords } from "#web/spaces/budget-entry"
import { FieldSaid, type Said } from "#web/spaces/entry-field"
import type { SpacesView, SpaceView } from "@/spaces/api"
import { inherited } from "@/spaces/model"
import { periodSchema, type Budget, type Period } from "@/spaces/refusal"
import { countText, IN_DOLLARS, IN_TOKENS, NO_BUDGET_HERE, partWords, PER, PERIOD_NAMES } from "@/spaces/text"

const TARGET = "pointer-coarse:min-h-11"
const DEFAULT_PERIOD: Period = "month"
const TOKENS_ONLY = "Work here stops at this many tokens, whatever they cost."
const NO_TOKENS = "No model can run here."
const BOTH = "Work here stops at whichever runs out first."
const NEAR_SPENT = "Close to what was spent here"

type Draft = { usd: string; tokens: string; per: Period }

interface Shown {
  value: Budget | undefined
  /** Gets undefined for no budget, and null while a field holds no number. */
  onChange: (value: Budget | undefined | null) => void
  problem: string | null
}

/** A budget in dollars, in tokens or in both. One line below the fields says what it means, or how to put a number right. */
function Fields({ value, onChange, problem, none, meaning, children }: Shown & {
  /** What leaving both fields empty means. */
  none: string
  meaning?: (usd: number, per: Period) => string
  children?: (fill: (budget: { usd: number; per: Period }) => void) => ReactNode
}) {
  const id = useId()
  const [draft, setDraft] = useState<Draft>({ usd: String(value?.usd ?? ""), tokens: value?.tokens === undefined ? "" : countText(value.tokens), per: value?.per ?? DEFAULT_PERIOD })
  const change = (next: Partial<Draft>) => {
    const edited = { ...draft, ...next }
    const [usd, tokens] = [readDollars(edited.usd).amount, readTokens(edited.tokens).amount]
    setDraft(edited)
    onChange(usd === null || tokens === null ? null : usd === undefined && tokens === undefined ? undefined : { usd, tokens, per: edited.per })
  }
  const usd = readDollars(draft.usd)
  const tokens = readTokens(draft.tokens)
  const sayAmounts = (): Said => {
    if (problem !== null) return { text: problem, wrong: true }
    if (tokens.amount === 0) return { text: NO_TOKENS }
    if (usd.amount !== undefined && tokens.amount !== undefined) return { text: BOTH }
    if (usd.amount !== undefined && usd.amount !== null) return { text: meaning?.(usd.amount, draft.per) ?? NO_BUDGET_HERE }
    return { text: tokens.amount === undefined ? none : TOKENS_ONLY }
  }
  return (
    <>
      <div className="flex flex-col gap-1">
        <div className="grid items-start gap-3 sm:grid-cols-3">
          <Field id={`${id}-usd`} label={IN_DOLLARS} problem={null}>
            <Input id={`${id}-usd`} inputMode="decimal" autoComplete="off" value={draft.usd} aria-invalid={usd.amount === null} aria-describedby={`${id}-said`} onChange={(event) => change({ usd: event.target.value })} className={TARGET} data-testid="budget-usd" />
          </Field>
          <Field id={`${id}-tokens`} label={IN_TOKENS} problem={null}>
            <Input id={`${id}-tokens`} inputMode="numeric" autoComplete="off" value={draft.tokens} aria-invalid={tokens.amount === null} aria-describedby={`${id}-said`} onChange={(event) => change({ tokens: event.target.value })} className={TARGET} data-testid="budget-tokens" />
          </Field>
          <Field id={`${id}-per`} label={PER} problem={null}>
            <Select value={draft.per} onValueChange={(per) => change({ per: per as Period })}>
              <SelectTrigger id={`${id}-per`} className={`w-full ${TARGET}`} data-testid="budget-per"><SelectValue /></SelectTrigger>
              <SelectContent>
                {periodSchema.options.map((period) => <SelectItem key={period} value={period} className={TARGET}>{PERIOD_NAMES[period]}</SelectItem>)}
              </SelectContent>
            </Select>
          </Field>
        </div>
        <FieldSaid id={`${id}-said`} said={usd.said ?? tokens.said ?? sayAmounts()} change={(text) => change(usd.said ? { usd: text } : { tokens: text })} focus={() => moveKeyboardTo(document.getElementById(`${id}-${usd.said ? "usd" : "tokens"}`))} testId="budget" />
      </div>
      {children?.(({ usd, per }) => change({ usd: String(usd), per }))}
    </>
  )
}

/** The budget of a space, with what it spent and budgets that fit that. Picking one only fills the fields. */
function OfSpace({ view, space, ...shown }: Shown & { view: SpacesView; space: SpaceView }) {
  const spent = space.spent_in
  const outer = inherited(view, space.id, "budget").at(-1)
  const near = budgetsNear(spent)
  return (
    <div className="flex flex-col gap-3">
      <p className="min-h-4 text-xs text-muted-foreground" data-testid="budget-spent">{spentWords(spent)}</p>
      <Fields
        {...shown}
        none={outer ? `No budget of its own. ${outer.space.name} has ${partWords(outer.value)} for everything in it.` : NO_BUDGET_HERE}
        meaning={(usd, per) => sayBudget(usd, per, spent, outer ? { space: outer.space.name, budget: outer.value } : null)}
      >
        {(fill) => near.length > 0 && (
          <div className="flex flex-col gap-1.5">
            <p className="text-xs font-medium text-muted-foreground">{NEAR_SPENT}</p>
            <div className="flex flex-wrap gap-1.5">
              {near.map((budget) => (
                <Button key={budget.per} type="button" size="sm" variant="outline" className={TARGET} onClick={() => fill(budget)} data-testid="budget-near" data-per={budget.per}>{`${money(budget.usd).replace(".00", "")} a ${budget.per}`}</Button>
              ))}
            </div>
          </div>
        )}
      </Fields>
    </div>
  )
}

/** A budget to fill in. For a space that exists, it comes with what the space spent. */
export function BudgetFields({ of, ...shown }: Shown & { of?: { view: SpacesView; space: SpaceView } }) {
  return of ? <OfSpace {...of} {...shown} /> : <Fields {...shown} none={NO_BUDGET_HERE} />
}
