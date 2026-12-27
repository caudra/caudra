import type { Said } from "#web/spaces/entry-field"
import type { SpaceView } from "@/spaces/api"
import type { Budget, Period } from "@/spaces/refusal"
import { NOT_DOLLARS, NOT_TOKENS } from "@/spaces/text"

type Spent = SpaceView["spent_in"]

const LOCALE = "en"
const CENTS = new Intl.NumberFormat(LOCALE, { style: "currency", currency: "USD" })
const COUNT = new Intl.NumberFormat(LOCALE)
const DOLLARS = /^(?:\d+\.?\d{0,2}|\.\d{1,2})$/
const TOKENS = /^\d+(?:[,\s]\d{3})*$|^\d+$/
/** A number that is one thousand to some people and one to others. */
const TWO_READINGS = /^[1-9]\d{0,2}[.,]\d{3}$/
const BELOW_A_CENT = /^\d*[.,]\d{3,}$/
const DECIMAL_COMMA = /^\d+,\d{1,2}$/
const SHORT = /^(\d+(?:[.,]\d+)?)\s*(k|m|thousand|million)$/i
const TIMES: Record<string, number> = { k: 1e3, thousand: 1e3, m: 1e6, million: 1e6 }
const NOW: Record<Period, string> = { day: "today", week: "this week", month: "this month" }
const OVER: Record<Period, string> = { day: "tomorrow", week: "next week", month: "next month" }
/** What a budget is rounded up to. */
const ROUND = [5, 10, 15, 20, 25, 30, 40, 50, 60, 75, 100, 125, 150, 200, 250, 300, 400, 500, 750, 1000]

export const money = (usd: number) => CENTS.format(usd)
const written = (text: string) => text.trim().replace(/^\$\s*/, "").replace(/\s*(?:usd|dollars?)$/i, "")
/** The number that "200k" or "1.5m" is short for. */
const longOf = (text: string): number | null => {
  const [, amount, unit] = SHORT.exec(text) ?? []
  return amount === undefined || unit === undefined ? null : Math.round(Number(amount.replace(",", ".")) * TIMES[unit.toLowerCase()]!)
}
const use = (...texts: string[]) => texts.map((text) => ({ label: `Use ${text}`, take: text }))

/** The amount in a field: undefined while it is empty, null while it holds no number, and then what is wrong. */
export interface Amount {
  amount: number | undefined | null
  said: Said | null
}

export function readDollars(text: string): Amount {
  const dollars = written(text)
  if (dollars === "") return { amount: undefined, said: null }
  if (DOLLARS.test(dollars)) return { amount: Number(dollars), said: null }
  const bare = dollars.replace(/[.,]/g, "")
  if (TWO_READINGS.test(dollars)) return { amount: null, said: { text: `Is that ${COUNT.format(Number(bare))} dollars, or ${dollars.split(/[.,]/)[0]}?`, wrong: true, fixes: use(bare, `${dollars.split(/[.,]/)[0]}.00`) } }
  if (DECIMAL_COMMA.test(dollars)) return { amount: null, said: { text: "Cents come after a dot.", wrong: true, fixes: use(dollars.replace(",", ".")) } }
  if (BELOW_A_CENT.test(dollars)) return { amount: null, said: { text: "The smallest step is one cent.", wrong: true, fixes: use((Math.ceil(Number(dollars.replace(",", ".")) * 100) / 100).toFixed(2)) } }
  const long = longOf(dollars)
  return { amount: null, said: { text: NOT_DOLLARS, wrong: true, ...(long !== null && { fixes: use(String(long)) }) } }
}

export function readTokens(text: string): Amount {
  const tokens = text.trim().replace(/\s*tokens?$/i, "")
  if (tokens === "") return { amount: undefined, said: null }
  if (TOKENS.test(tokens)) return { amount: Number(tokens.replace(/[,\s]/g, "")), said: null }
  const long = longOf(tokens)
  return { amount: null, said: { text: long === null ? NOT_TOKENS : "Write the whole number.", wrong: true, ...(long !== null && { fixes: use(COUNT.format(long)) }) } }
}

/** What the budget `usd` a `per` means for a space that spent `spent`, and for the budget `above` it. */
export function sayBudget(usd: number, per: Period, spent: Spent, above: { space: string; budget: Budget } | null): string {
  if (above?.budget.usd !== undefined && above.budget.per === per && usd > above.budget.usd) return `${above.space} has ${money(above.budget.usd)} a ${per} for everything in it, so that runs out first.`
  if (usd === 0) return "Only models that cost nothing can run here."
  const gone = spent[per].usd
  if (gone >= usd) return `${money(gone)} is spent ${NOW[per]}, so work here would stop now and go on ${OVER[per]}.`
  return `${money(gone)} of it is spent ${NOW[per]}. ${money(usd - gone)} is left.`
}

/** Budgets that fit what the space spent, each a little above it. */
export const budgetsNear = (spent: Spent): { usd: number; per: Period; spent: number }[] =>
  (["day", "week", "month"] as const).flatMap((per) => {
    const gone = spent[per].usd
    const usd = ROUND.find((amount) => amount > gone * 1.05)
    return gone === 0 || usd === undefined ? [] : [{ usd, per, spent: gone }]
  })
export const spentWords = ({ day, week, month }: Spent) => `Spent here: ${money(day.usd)} today · ${money(week.usd)} this week · ${money(month.usd)} this month`
