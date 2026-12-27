import { byteSize } from "@/chat/tools/output"
import { GENERAL, type SpaceId } from "@/spaces/api"
import type { MailToken, NewMailToken, TokenChange, TokenPolicy, TokenSettings } from "@/webhooks/api"

const MIB = 1024 * 1024
const MAX_LABEL_BYTES = 256
const MAX_SCOPES = 64
const MAX_COUNT = 2 ** 32 - 1
const SCOPE_SEPARATOR = /[\s,]+/
const WHOLE_NUMBER = /^\d+$/
const DECIMAL = /^\d*\.?\d+$/
const COUNT = new Intl.NumberFormat()

export const DEFAULT_SETTINGS: TokenSettings = {
  label: "",
  scopes: { aliases: [], topics: [] },
  policy: "hold",
  rate_per_minute: 60,
  daily_messages: 1000,
  daily_bytes: 32 * MIB,
}

export const LABEL_REQUIRED = "Give the token a label."
export const LABEL_TOO_LONG = `A label holds at most ${MAX_LABEL_BYTES} bytes.`
export const SCOPE_REQUIRED = "List at least one messaging name or topic pattern."
export const TOO_MANY_SCOPES = `List at most ${MAX_SCOPES} messaging names.`
export const COUNT_INVALID = `Enter a whole number from 1 to ${COUNT.format(MAX_COUNT)}.`
export const SIZE_INVALID = "Enter a size above 0 MiB."

/** The token form as typed: every field is text until it parses. */
export interface TokenForm {
  label: string
  space: SpaceId
  aliases: string
  topics: string
  policy: TokenPolicy
  ratePerMinute: string
  dailyMessages: string
  dailyMib: string
  signed: boolean
}

export type FormProblems = Partial<Record<"label" | "scopes" | "ratePerMinute" | "dailyMessages" | "dailyMib", string>>

export type ParsedForm = { ok: true; token: NewMailToken } | { ok: false; problems: FormProblems }

/** The form filled with `settings`, the defaults for a new token. */
export function formOf(settings: TokenSettings = DEFAULT_SETTINGS): TokenForm {
  return {
    label: settings.label,
    space: settings.scopes.space ?? GENERAL,
    aliases: settings.scopes.aliases.join(" "),
    topics: settings.scopes.topics.join(" "),
    policy: settings.policy,
    ratePerMinute: String(settings.rate_per_minute),
    dailyMessages: String(settings.daily_messages),
    dailyMib: String(settings.daily_bytes / MIB),
    signed: false,
  }
}

function scopeList(text: string): string[] {
  return [...new Set(text.split(SCOPE_SEPARATOR).filter(Boolean))]
}

function count(text: string): number | null {
  const value = Number(text.trim())
  return WHOLE_NUMBER.test(text.trim()) && value >= 1 && value <= MAX_COUNT ? value : null
}

function bytes(mib: string): number | null {
  const value = Math.round(Number(mib.trim()) * MIB)
  return DECIMAL.test(mib.trim()) && value >= 1 && Number.isSafeInteger(value) ? value : null
}

/** The token the form asks for, or what to fix first. The hub still checks
 * each name and topic pattern. */
export function parseForm(form: TokenForm): ParsedForm {
  const label = form.label.trim()
  const aliases = scopeList(form.aliases)
  const topics = scopeList(form.topics)
  const rate = count(form.ratePerMinute)
  const messages = count(form.dailyMessages)
  const dailyBytes = bytes(form.dailyMib)
  const problems: FormProblems = {}
  if (label === "") problems.label = LABEL_REQUIRED
  else if (new TextEncoder().encode(label).length > MAX_LABEL_BYTES) problems.label = LABEL_TOO_LONG
  if (aliases.length + topics.length === 0) problems.scopes = SCOPE_REQUIRED
  else if (aliases.length > MAX_SCOPES) problems.scopes = TOO_MANY_SCOPES
  if (rate === null) problems.ratePerMinute = COUNT_INVALID
  if (messages === null) problems.dailyMessages = COUNT_INVALID
  if (dailyBytes === null) problems.dailyMib = SIZE_INVALID
  if (rate === null || messages === null || dailyBytes === null || Object.keys(problems).length > 0) return { ok: false, problems }
  return {
    ok: true,
    token: { label, scopes: { aliases, topics, space: form.space === GENERAL ? undefined : form.space }, policy: form.policy, rate_per_minute: rate, daily_messages: messages, daily_bytes: dailyBytes, signed: form.signed },
  }
}

const sameList = (left: string[], right: string[]) => left.length === right.length && left.every((item, index) => item === right[index])

/** What `wanted` changes about `token`, which an empty change leaves as it is. */
export function changeOf(token: MailToken, wanted: TokenSettings): TokenChange {
  const change: TokenChange = {}
  if (wanted.label !== token.label) change.label = wanted.label
  if (!sameList(wanted.scopes.aliases, token.scopes.aliases) || !sameList(wanted.scopes.topics, token.scopes.topics)) change.scopes = wanted.scopes
  if (wanted.policy !== token.policy) change.policy = wanted.policy
  if (wanted.rate_per_minute !== token.rate_per_minute) change.rate_per_minute = wanted.rate_per_minute
  if (wanted.daily_messages !== token.daily_messages) change.daily_messages = wanted.daily_messages
  if (wanted.daily_bytes !== token.daily_bytes) change.daily_bytes = wanted.daily_bytes
  return change
}

/** A token's limits, as in "60 requests a minute · 1,000 messages a day · 32 MiB of text a day". */
export function limitsText(token: Pick<MailToken, "rate_per_minute" | "daily_messages" | "daily_bytes">): string {
  const mib = token.daily_bytes / MIB
  return [
    `${COUNT.format(token.rate_per_minute)} requests a minute`,
    `${COUNT.format(token.daily_messages)} messages a day`,
    `${Number.isInteger(mib) ? `${COUNT.format(mib)} MiB` : byteSize(token.daily_bytes)} of text a day`,
  ].join(" · ")
}
