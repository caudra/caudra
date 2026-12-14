import { expect, test } from "bun:test"

import type { RenameWarning } from "@/providers/api"
import { LENT_SLUG_RULES, reservedText, SLUG_RULES, slugProblem, warningText } from "@/providers/rename"
import { P } from "@/providers/text"

const TAKEN = ["anthropic", "ninfer-4090"]

test.each(["ninfer-5090", "a", "0", "a1-b2-c3", "a".repeat(128)])("the slug %p is free", (slug) => {
  expect(slugProblem(slug, TAKEN)).toBeNull()
})

test.each([
  ["Ninfer", SLUG_RULES],
  ["-ninfer", SLUG_RULES],
  ["ninfer-", SLUG_RULES],
  ["nin--fer", SLUG_RULES],
  ["nin_fer", SLUG_RULES],
  ["nin.fer", SLUG_RULES],
  ["nïnfer", SLUG_RULES],
  ["a".repeat(129), SLUG_RULES],
  ["switching", reservedText("switching")],
  ["version", reservedText("version")],
  ["ninfer-4090", P.taken],
])("the slug %p is refused", (slug, problem) => {
  expect(slugProblem(slug, TAKEN)).toBe(problem)
})

test.each<[string, string | null]>([
  ["a".repeat(64), null],
  ["a".repeat(65), LENT_SLUG_RULES],
  ["Ninfer", SLUG_RULES],
])("a lent provider's slug %p keeps to what nodes take", (slug, problem) => {
  expect(slugProblem(slug, TAKEN, true)).toBe(problem)
})

test.each<[RenameWarning, string | null]>([
  [{ kind: "env_name", from: "OLD_API_KEY", to: "NEW_API_KEY", set: false }, "The provider now reads NEW_API_KEY instead of OLD_API_KEY."],
  [{ kind: "env_name", from: "OLD_BASE_URL", to: "NEW_BASE_URL", set: true }, "The provider now reads NEW_BASE_URL instead of OLD_BASE_URL. Move the value of OLD_BASE_URL to NEW_BASE_URL."],
  [{ kind: "key_env_written", name: "OLD_API_KEY" }, "The provider keeps reading its key from OLD_API_KEY, because its api_key now reads {env:OLD_API_KEY}."],
  [{ kind: "model_filter", key: "allowed_models", pattern: "old/*" }, "allowed_models in caudra.toml still matches the old slug with old/*. Edit it to match the new one."],
  [{ kind: "steering_kept", key: "old/gpt-5" }, "Steering in caudra.toml keeps its settings for old/gpt-5, because the new slug already had settings for that model. Merge them by hand."],
  [{ kind: "history_kept", rows: 1 }, "1 history row stays under the old slug, because the new slug already had the same rows."],
  [{ kind: "later" }, null],
])("a warning reads as what to change by hand", (warning, text) => {
  expect(warningText(warning)).toBe(text)
})
