import { useId, useState } from "react"

import { Input } from "#web/components/ui/input"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { Field } from "#web/env/env-sections"
import { periodSchema, type Budget, type Period } from "@/spaces/refusal"
import { countText, IN_DOLLARS, IN_TOKENS, NO_BUDGET_HERE, NOT_DOLLARS, NOT_TOKENS, PER, PERIOD_NAMES } from "@/spaces/text"

const TARGET = "pointer-coarse:min-h-11"
const DIGIT_SEPARATORS = /[,\s]/g
const DEFAULT_PERIOD: Period = "month"

/** The amount `text` writes, undefined for an empty field and null for one that holds no amount of zero or more. */
function amountIn(text: string, whole: boolean): number | undefined | null {
  const written = text.trim()
  if (written === "") return undefined
  const amount = Number(whole ? written.replace(DIGIT_SEPARATORS, "") : written)
  return amount >= 0 && (whole ? Number.isSafeInteger(amount) : Number.isFinite(amount)) ? amount : null
}

/** A budget in dollars, in tokens or in both. `onChange` gets undefined for none and null while a field holds no number. */
export function BudgetFields({ value, onChange, problem }: { value: Budget | undefined; onChange: (value: Budget | undefined | null) => void; problem: string | null }) {
  const id = useId()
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
    <>
      <div className="grid items-start gap-3 sm:grid-cols-3">
        <Field id={`${id}-usd`} label={IN_DOLLARS} problem={usd === null ? NOT_DOLLARS : null}>
          <Input id={`${id}-usd`} inputMode="decimal" autoComplete="off" value={draft.usd} aria-invalid={usd === null} aria-describedby={`${id}-usd-hint`} onChange={(event) => change({ usd: event.target.value })} className={TARGET} data-testid="budget-usd" />
        </Field>
        <Field id={`${id}-tokens`} label={IN_TOKENS} problem={tokens === null ? NOT_TOKENS : null}>
          <Input id={`${id}-tokens`} inputMode="numeric" autoComplete="off" value={draft.tokens} aria-invalid={tokens === null} aria-describedby={`${id}-tokens-hint`} onChange={(event) => change({ tokens: event.target.value })} className={TARGET} data-testid="budget-tokens" />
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
      {problem !== null && <p role="alert" className="text-xs text-destructive">{problem}</p>}
      <p className="text-xs text-muted-foreground">{NO_BUDGET_HERE}</p>
    </>
  )
}
