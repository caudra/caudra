import { expect, test } from "bun:test"
import type { Root } from "hast"
import { autolinkText, autolinkUrl, numberedLink, rehypeAutolinks } from "./autolinks"
import type { Autolink } from "@/integrations/schema"
import { completionTrigger, insertCompletion } from "./completion"

const REPO = { host: "forge.example.test", repo: "team/project" }
const RULES: Autolink[] = [
  { form: "number", sigil: "#", kinds: ["issue", "change_request"], url: "https://{host}/{repo}/issues/{number}" },
  { form: "repo_number", sigil: "#", kinds: ["issue", "change_request"], url: "https://{host}/{repo}/issues/{number}" },
  { form: "number", sigil: "!", kinds: ["change_request"], url: "https://{host}/{repo}/changes/{number}" },
  { form: "commit", sigil: null, kinds: ["commit"], url: "https://{host}/{repo}/commit/{sha}" },
  { form: "user", sigil: "@", kinds: ["user"], url: "https://{host}/{login}" },
  { form: "team", sigil: "@", kinds: ["team"], url: "https://{host}/orgs/{org}/teams/{team}" },
]
const links = (text: string) => autolinkText(text, REPO, RULES).filter(node => node.type === "element").map(node => node.properties.href)

test("descriptor templates link numbers, cross-repo references, commits, people and teams", () => {
  expect(links("See #12, other/repo#3, !7, a12bc34, @ada and @team/reviewers.")).toEqual([
    `https://${REPO.host}/${REPO.repo}/issues/12`, `https://${REPO.host}/other/repo/issues/3`, `https://${REPO.host}/${REPO.repo}/changes/7`,
    `https://${REPO.host}/${REPO.repo}/commit/a12bc34`, `https://${REPO.host}/ada`, `https://${REPO.host}/orgs/team/teams/reviewers`,
  ])
  expect(links("word#12 你#12 #12你 mail@host.test 1234567 abc123 a12bc34extra @name/team/extra")).toEqual([])
  expect(autolinkUrl({ ...RULES[0]!, url: "javascript:alert(1)" }, REPO, "#1")).toBeNull()
})

test("the rehype pass skips existing links and code, including raw HTML code", () => {
  const tree: Root = { type: "root", children: [
    { type: "element", tagName: "p", properties: {}, children: [{ type: "text", value: "#12" }] },
    ...["a", "pre", "code"].map(tagName => ({ type: "element" as const, tagName, properties: {}, children: [{ type: "text" as const, value: "#12" }] })),
  ] }
  rehypeAutolinks(REPO, RULES)()(tree)
  expect(tree.children[0]).toMatchObject({ children: [{ type: "element", tagName: "a" }] })
  for (const node of tree.children.slice(1)) expect(node).toMatchObject({ children: [{ type: "text", value: "#12" }] })
})

test("autolink parsing has a generous linear time bound on hostile tokens", () => {
  const text = `${".".repeat(200_000)}x ${"a/".repeat(100_000)}x ${"#".repeat(200_000)}x`
  const started = performance.now()
  expect(links(text)).toEqual([])
  expect(performance.now() - started).toBeLessThan(1000)
})

test("numbered links preserve repository and host identity without service-name branches", () => {
  expect(numberedLink(`https://${REPO.host}/another/repo/issues/7`, REPO, RULES)).toEqual({ repo: "another/repo", number: 7, sigil: "#" })
  expect(numberedLink(`https://${REPO.host}/${REPO.repo}/review/8`, REPO, RULES, `https://${REPO.host}/${REPO.repo}/review/7`)).toEqual({ repo: REPO.repo, number: 8, sigil: "#" })
  expect(numberedLink(`https://${REPO.host}:8443/${REPO.repo}/issues/7`, REPO, RULES)).toBeNull()
})

test.each(["#12", "See !", "Hello @char", "(#7", "\n@team/name"])("completion detects %s at the caret", text => {
  expect(completionTrigger(text, text.length, text.length, ["#", "!", "@"])?.query).toBe(text.slice(Math.max(text.lastIndexOf("#"), text.lastIndexOf("!"), text.lastIndexOf("@")) + 1))
})
test.each(["mail@host", "https://host/#12", "\\#12", "`#12", "```\n#12", "#" + "a".repeat(129)])("completion ignores %s", text => {
  const trigger = completionTrigger(text, text.length, text.length, ["#", "!", "@"])
  expect(trigger).toBeNull()
})
test("completion ignores selection and unavailable sigils, and preserves following text on insertion", () => {
  expect(completionTrigger("!12", 3, 3, ["#"])).toBeNull()
  expect(completionTrigger("#12", 1, 3, ["#"])).toBeNull()
  const text = "See #1 next"
  expect(insertCompletion(text, completionTrigger(text, 6, 6, ["#"])!, "12")).toEqual({ text: "See #12  next", caret: 8 })
})
