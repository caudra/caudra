import { expect, test } from "bun:test"

import { RELEASE } from "@/test/spaces"
import type { MailToken } from "@/webhooks/api"
import { changeOf, COUNT_INVALID, DEFAULT_SETTINGS, formOf, LABEL_REQUIRED, LABEL_TOO_LONG, limitsText, parseForm, SCOPE_REQUIRED, SIZE_INVALID, type TokenForm } from "#web/webhooks/model"

const MIB = 1024 * 1024
const TOKEN: MailToken = {
  ...DEFAULT_SETTINGS,
  id: "mtk_01",
  label: "nightly-ci",
  scopes: { aliases: ["@ci-watcher"], topics: ["ci.**"] },
  daily_bytes: 1000,
  signed: false,
  created_ms: 0,
  revoked_ms: null,
  last_used_ms: null,
}

function filled(change: Partial<TokenForm>): TokenForm {
  return { ...formOf(), label: "nightly-ci", aliases: "@ci-watcher", ...change }
}

test("a filled form parses into the token it asks for, with scopes split and deduplicated", () => {
  expect(parseForm(filled({ aliases: " @a, @b @a ", topics: "ci.**,\nhome.*", policy: "accept", dailyMib: "0.5", signed: true }))).toEqual({
    ok: true,
    token: { label: "nightly-ci", scopes: { aliases: ["@a", "@b"], topics: ["ci.**", "home.*"] }, policy: "accept", rate_per_minute: 60, daily_messages: 1000, daily_bytes: MIB / 2, signed: true },
  })
})

test.each([
  ["no label", { label: "  " }, { label: LABEL_REQUIRED }],
  ["a label over 256 bytes", { label: "é".repeat(129) }, { label: LABEL_TOO_LONG }],
  ["no scope", { aliases: " , ", topics: "" }, { scopes: SCOPE_REQUIRED }],
  ["a zero rate", { ratePerMinute: "0" }, { ratePerMinute: COUNT_INVALID }],
  ["a fractional message count", { dailyMessages: "1.5" }, { dailyMessages: COUNT_INVALID }],
  ["a count over u32", { dailyMessages: String(2 ** 32) }, { dailyMessages: COUNT_INVALID }],
  ["a size in words", { dailyMib: "lots" }, { dailyMib: SIZE_INVALID }],
  ["a size below one byte", { dailyMib: "0.0000001" }, { dailyMib: SIZE_INVALID }],
] as const)("a form with %s names the field to fix", (_, change, problems) => {
  expect(parseForm(filled(change))).toEqual({ ok: false, problems })
})

test("a token's form parses back to its own settings, so saving it unchanged changes nothing", () => {
  const parsed = parseForm(formOf(TOKEN))
  expect(parsed.ok && changeOf(TOKEN, parsed.token)).toEqual({})
})

test("a change carries only what differs, and the scopes whole", () => {
  const parsed = parseForm({ ...formOf(TOKEN), topics: "ci.** deploy.*", ratePerMinute: "5" })
  expect(parsed.ok && changeOf(TOKEN, parsed.token)).toEqual({ scopes: { aliases: ["@ci-watcher"], topics: ["ci.**", "deploy.*"] }, rate_per_minute: 5 })
})

test("a change of its scopes leaves a token in its space", () => {
  const token = { ...TOKEN, scopes: { ...TOKEN.scopes, space: RELEASE } }
  const parsed = parseForm({ ...formOf(token), topics: "deploy.*" })
  expect(parsed.ok && changeOf(token, parsed.token)).toEqual({ scopes: { aliases: ["@ci-watcher"], topics: ["deploy.*"], space: RELEASE } })
})

test.each([
  [32 * MIB, "60 requests a minute · 1,000 messages a day · 32 MiB of text a day"],
  [1000, "60 requests a minute · 1,000 messages a day · 1000 bytes of text a day"],
  [MIB / 2, "60 requests a minute · 1,000 messages a day · 512 KiB of text a day"],
])("%d bytes a day reads %s", (daily_bytes, text) => {
  expect(limitsText({ ...DEFAULT_SETTINGS, daily_bytes })).toBe(text)
})
