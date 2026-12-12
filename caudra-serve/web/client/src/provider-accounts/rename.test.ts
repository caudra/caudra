import { expect, test } from "bun:test"

import { Refused } from "@/lib/api"
import { AUTO_RESERVED, BUSY_RENAME, existsText, GONE_RENAME, lendingKeptText, NAME_RULES, nameProblem, PARTLY_RENAMED, renameFailure, STALE_RENAME, type RenameFailure } from "@/provider-accounts/rename"

const PROVIDER = "Anthropic"
const FROM = "work"
const TO = "team"
const SAID = "This node's providers.toml waits for a format upgrade"

test.each(["work", "0", "team-2_b", "a".repeat(64)])("the name %p is taken", (name) => {
  expect(nameProblem(name)).toBeNull()
})

test.each([
  ["", NAME_RULES],
  ["Work", NAME_RULES],
  ["-work", NAME_RULES],
  ["_work", NAME_RULES],
  ["work.2", NAME_RULES],
  ["wörk", NAME_RULES],
  ["a".repeat(65), NAME_RULES],
  ["auto", AUTO_RESERVED],
])("the name %p is refused", (name, problem) => {
  expect(nameProblem(name)).toBe(problem)
})

const refused = (status: number, kind?: string) => new Refused(SAID, status, kind === undefined ? undefined : { error: SAID, kind })

test.each<[unknown, RenameFailure]>([
  [refused(412, "stale_revision"), { kind: "reread", message: STALE_RENAME }],
  [refused(404, "unknown_provider_account"), { kind: "reread", message: GONE_RENAME }],
  [refused(409, "provider_account_exists"), { kind: "refused", message: existsText(PROVIDER, TO) }],
  [refused(503, "provider_accounts_busy"), { kind: "refused", message: BUSY_RENAME }],
  [refused(500, "lending_kept"), { kind: "renamed", message: lendingKeptText(FROM, TO) }],
  [refused(500, "partly_renamed"), { kind: "reread", message: PARTLY_RENAMED }],
  [refused(409, "migration_pending"), { kind: "refused", message: SAID }],
  [new Error(SAID), { kind: "refused", message: SAID }],
])("a refusal reads as what the page does next", (error, failure) => {
  expect(renameFailure(error, PROVIDER, FROM, TO)).toEqual(failure)
})
