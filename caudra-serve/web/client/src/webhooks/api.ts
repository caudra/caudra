import { z } from "zod"

import { Refused, signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store/shell"

export const TOKENS_PATH = "/api/mail/tokens"
/** A hub may lack webhooks or fail to start its mail router. */
const MESSAGING_UNAVAILABLE_STATUSES = [404, 503]

export const INVALID_TOKEN = "invalid_token"
const TOKEN_NOT_FOUND = "token_not_found"
const MAIL_UNAVAILABLE = "mail_unavailable"
export const REFUSED_SETTINGS = "The hub refused these settings. Check the label, each messaging name, and each topic pattern."
const REASONS: Record<string, string> = {
  [INVALID_TOKEN]: REFUSED_SETTINGS,
  [TOKEN_NOT_FOUND]: "The hub has no such token, or it was revoked.",
  [MAIL_UNAVAILABLE]: "The hub could not save the webhook token.",
}

const millis = z.number().int().nonnegative()
const policySchema = z.enum(["hold", "accept"])

const scopesSchema = z.object({
  aliases: z.array(z.string()).default([]),
  topics: z.array(z.string()).default([]),
  /** Where the names and topics are, left out for General. */
  space: z.string().optional(),
})

const mailTokenSchema = z.object({
  id: z.string(),
  label: z.string(),
  scopes: scopesSchema,
  policy: policySchema,
  rate_per_minute: z.number().int().positive(),
  daily_messages: z.number().int().positive(),
  daily_bytes: z.number().int().positive(),
  signed: z.boolean(),
  created_ms: millis,
  revoked_ms: millis.nullable(),
  last_used_ms: millis.nullable(),
})

const createdSchema = z.object({
  token: mailTokenSchema,
  secret: z.string(),
  signing_key: z.string().optional(),
})

export type MailToken = z.infer<typeof mailTokenSchema>
export type TokenPolicy = z.infer<typeof policySchema>
/** What a sender needs, which the hub answers once and never again. */
export type CreatedMailToken = z.infer<typeof createdSchema>
export type TokenSettings = Pick<MailToken, "label" | "scopes" | "policy" | "rate_per_minute" | "daily_messages" | "daily_bytes">
export type NewMailToken = TokenSettings & { signed: boolean }
export type TokenChange = Partial<TokenSettings>

export class MessagingUnavailable extends Error {}

export interface MailTokensApi {
  list: () => Promise<MailToken[]>
  create: (token: NewMailToken) => Promise<CreatedMailToken>
  change: (id: string, change: TokenChange) => Promise<MailToken>
  revoke: (id: string) => Promise<void>
}

export function tokenPath(id: string): string {
  return `${TOKENS_PATH}/${encodeURIComponent(id)}`
}

const reasonSchema = z.object({ reason: z.string() })

/** What a refusal's `{"reason": ...}` body means, or the refusal as the hub said it. */
function explained(refused: Refused): Error {
  let reason: string | undefined
  try {
    reason = reasonSchema.safeParse(JSON.parse(refused.message)).data?.reason
  } catch {
    return refused
  }
  return reason !== undefined && Object.hasOwn(REASONS, reason) ? new Error(REASONS[reason]) : refused
}

/** The hub's webhook tokens, as the signed-in browser. Listing throws
 * `MessagingUnavailable` when the hub cannot accept webhooks. */
export function mailTokensApi(fetch: Fetch, storage: TokenStorage): MailTokensApi {
  const signed = signedIn(fetch, storage)
  async function send(path: string, init?: RequestInit): Promise<Response> {
    try {
      return await signed(path, init)
    } catch (error) {
      if (!(error instanceof Refused)) throw error
      if (init === undefined && MESSAGING_UNAVAILABLE_STATUSES.includes(error.status)) throw new MessagingUnavailable(error.message)
      throw explained(error)
    }
  }
  const json = (method: string, body: unknown): RequestInit => ({ method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })
  return {
    list: async () => z.array(mailTokenSchema).parse(await (await send(TOKENS_PATH)).json()),
    create: async (token) => createdSchema.parse(await (await send(TOKENS_PATH, json("POST", token))).json()),
    change: async (id, change) => mailTokenSchema.parse(await (await send(tokenPath(id), json("PATCH", change))).json()),
    revoke: async (id) => {
      await send(tokenPath(id), { method: "DELETE" })
    },
  }
}
