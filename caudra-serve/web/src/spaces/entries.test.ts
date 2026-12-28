import { expect, test } from "bun:test"

import { budgetsNear, readDollars, readTokens, sayBudget } from "#web/spaces/budget-entry"
import { patternWords, reachesOf, sayCommand } from "#web/spaces/command-entry"
import { sayWebsite, siteOfLink } from "#web/spaces/website-entry"
import { alreadyCovers, NO_DOLLARS, NO_TOKENS, NOT_DOLLARS, NOT_TOKENS } from "@/spaces/text"

const EMPTY = { names: [], known: ["github.com"], only: true, link: null }
const SPENT = { day: { usd: 0, tokens: 0 }, week: { usd: 46.2, tokens: 70 }, month: { usd: 184.6, tokens: 200 } }

test.each([
  [" http://user:password@host:8443/path?x=1\n", "host"],
  ["https://www.GitHub.com/file", "github.com"],
  ["https://www.com/file", "www.com"],
  ["docs.github.com:443/a", "docs.github.com"],
  ["http://[::1]:8080/health", "[::1]"],
  ["https://one.test two.test", null],
  ["not a host", null],
])("a pasted link %s supplies only its host", (text, host) => {
  const link = siteOfLink(text!)
  expect(link).toBe(host)
  if (link) expect(sayWebsite(link, { ...EMPTY, link }).name).toBe(host)
})

test.each<[string, string | null, string?]>([
  ["  GitHub.COM. ", "github.com", undefined],
  ["www.github.com", "www.github.com", "github.com"],
  ["www.com", "www.com", undefined],
  ["my_bucket.s3.amazonaws.com", "my_bucket.s3.amazonaws.com", undefined],
  ["127.0.0.1", "127.0.0.1", undefined],
  ["[::1]", "[::1]", undefined],
  ["[::1]:9000", null, "[::1]"],
  ["*.github.com", null, "github.com"],
  ["github.com:443", null, "github.com"],
  ["github.com/docs", null, "github.com"],
  ["name", null, undefined],
  ["a.test, b.test", null, undefined],
  ["999.0.0.1", null, undefined],
])("a website entered as %s and the correction it offers", (text, value, fix) => {
  const { said, name } = sayWebsite(text, EMPTY)
  expect([name, said.fixes?.[0]?.take]).toEqual([value, fix])
})

test("a part of a website finds those in the list and is none itself", () => {
  expect(["github", "hub", "name"].map((text) => [sayWebsite(text, EMPTY).name, sayWebsite(text, EMPTY).said.finds])).toEqual([[null, true], [null, true], [null, undefined]])
})

test("a website within one of the list needs no entry of its own", () => {
  const { name, held, said } = sayWebsite("docs.github.com", { ...EMPTY, names: ["github.com"] })
  expect([name, held, said.text]).toEqual([null, true, alreadyCovers("github.com", "docs.github.com")])
})

test.each<[string, string | null, string | undefined]>([
  [" git  push\torigin  ", "git push origin", undefined],
  ["git push", "git push", "git push *"],
  ["git push*", null, "git push *"],
  ["git * push", null, "git *"],
  ["git push && npm publish", null, "git push"],
  ["git push\nnpm publish", null, "git push"],
  ["git push | cat", null, "git push"],
  ["git commit -m 'a  note'", "git commit -m 'a  note'", undefined],
  ["git commit -m 'a note' *", null, "git commit *"],
  ["a b c d e f g h i", "a b c d e f g h i", undefined],
  ["a b c d e f g h *", null, "a b *"],
  ["*", null, undefined],
])("the command %s never adds a correction instead of what was typed", (text, value, fix) => {
  const { name, said } = sayCommand(text, { names: [], above: [], picked: null })
  expect([name, said.fixes?.[0]?.take]).toEqual([value, fix])
})

test.each(["npm run deploy:*", "gh pr list --repo=*", "npm install pkg@*", "gh api repos/team/*", "gh api repos/team/* *"])("%s leaves the end of one argument open", (pattern) => {
  const { name, said } = sayCommand(pattern, { names: [], above: [], picked: null })
  expect(name).toBe(pattern)
  expect(said.text).toContain("argument")
  expect(patternWords(pattern)).toContain("argument")
})

test.each<[string, (string | undefined)[]]>([
  ["git push origin main", ["git push origin main", "git push *", "git *"]],
  ["git commit -m 'two  words'", ["git commit -m 'two  words'", "git commit *", "git *"]],
  ["a b c d e f g h i", ["a b c d e f g h i", "a b *", "a *"]],
  ["ls -la", ["ls -la", undefined, "ls *"]],
  ["git push && git status", []],
  ["*", []],
])("a choice of how much of %s to block", (text, patterns) => {
  expect(reachesOf(text).map((reach) => reach?.pattern)).toEqual(patterns)
})

test.each<[string, number | undefined | null, string[]]>([
  ["", undefined, []], ["0", 0, []], ["20 $", 20, []], ["$ 12.50", 12.5, []], ["7,50", null, ["7.50"]],
  ["1.000", null, ["1000", "1.00"]], ["1,000", null, ["1000", "1.00"]], ["0.001", null, ["0.01"]], ["0.070", null, ["0.07"]],
])("dollars written as %s", (text, amount, fixes) => {
  const read = readDollars(text)
  expect([read.amount, read.said?.fixes?.map(({ take }) => take) ?? []]).toEqual([amount, fixes])
})

test.each<[string, number | undefined | null, string | undefined]>([
  ["", undefined, undefined], ["0", 0, undefined], ["1,000", 1000, undefined], ["5 000 000", 5e6, undefined],
  ["200k", null, "200,000"], ["5m", null, "5,000,000"], ["1.5m", null, "1,500,000"],
])("tokens written as %s", (text, amount, fix) => {
  const read = readTokens(text)
  expect([read.amount, read.said?.fixes?.[0]?.take]).toEqual([amount, fix])
})

test.each(["-1", "0x10", "1e6", "$", "tokens", "9".repeat(400), "1,500k", "1.500m"])("%s is neither dollars nor tokens and gets no suggested amount", (text) => {
  expect([readDollars(text).said, readTokens(text).said]).toEqual([{ text: NOT_DOLLARS, wrong: true }, { text: NOT_TOKENS, wrong: true }])
})

test("only periods with spending suggest a budget", () => {
  expect(budgetsNear(SPENT).map(({ per, usd }) => [per, usd])).toEqual([["week", 50], ["month", 200]])
})

test.each<[number | undefined, number | undefined, string]>([
  [0, undefined, NO_DOLLARS], [0, 0, NO_TOKENS], [undefined, 70, "No model could run until next week"],
  [20, 200, "Paid models would stop now"], [50, undefined, "$3.80 is left"],
])("a budget of %s dollars and %s tokens accounts for what was already spent", (usd, tokens, expected) => {
  expect(sayBudget({ usd, tokens, per: "week" }, SPENT)).toContain(expected)
})
