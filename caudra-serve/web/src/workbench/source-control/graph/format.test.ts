import { expect, test } from "bun:test"

import { REQUEST } from "#web/integrations/testing"
import {
  baseText, commitCount, fetchedText, isMerged, labelTitle, requestTitle, MAX_DIVERGENCE, NO_REF_STATES, refLabels, refStates, relativeTime, splitRemoteBranch,
  type BaseState, type BranchState, type Label, type Ref, type RefStates,
} from "./format"
import type { GraphRequest } from "./requests"

const NOW_MS = 1_700_000_000_000
const NOW = NOW_MS / 1000

test.each<[number, string]>([
  [0, "now"],
  [90, "1 minute ago"],
  [3 * 3600, "3 hours ago"],
  [2 * 24 * 3600, "2 days ago"],
  [400 * 24 * 3600, "last year"],
])("%p seconds ago reads %p", (elapsed, expected) => {
  expect(relativeTime(NOW - elapsed, NOW_MS)).toBe(expected)
})

test.each<[number, string]>([
  [0, "Fetched just now"],
  [-30, "Fetched just now"],
  [5 * 60, "Fetched 5 minutes ago"],
])("a fetch %p seconds ago reads %p", (elapsed, expected) => {
  expect(fetchedText(NOW - elapsed, NOW_MS)).toBe(expected)
})

const head = (name: string): Ref => ({ kind: "head", name })
const branch = (name: string): Ref => ({ kind: "branch", name })
const remote = (name: string): Ref => ({ kind: "remote", name })
const tag = (name: string): Ref => ({ kind: "tag", name })

const MERGED: BaseState = { state: "merged" }
const UNMERGED: BaseState = { state: "unmerged", ahead: 3 }
const ORPHANED: BaseState = { state: "orphaned" }

function states(current: string | null, branches: Partial<BranchState>[]): RefStates {
  return refStates({
    current,
    branch_states: { default: { name: "origin/main", target: "0".repeat(40) }, branches: branches.map(state => ({ name: "", kind: "branch", upstream: null, base: null, ...state })) },
  })
}

const name = ({ ref, twin }: Label) => twin ? `${ref.name}+${twin.name}` : ref.name

test.each<[string, Ref[], RefStates, string[]]>([
  ["a detached HEAD takes no label", [head("HEAD"), branch("topic"), tag("v1")], NO_REF_STATES, ["topic", "v1"]],
  ["no refs take no labels", [], NO_REF_STATES, []],
  ["a branch and its upstream on one commit share a label", [head("main"), remote("origin/main")],
    states("main", [{ name: "main", upstream: { name: "origin/main", ahead: 0, behind: 0 } }]), ["main+origin/main"]],
  ["an upstream elsewhere keeps its own label", [branch("topic"), remote("origin/topic")],
    states(null, [{ name: "topic", upstream: { name: "origin/other", ahead: 0, behind: 0 } }]), ["topic", "origin/topic"]],
  ["the checked-out branch's upstream comes before other branches", [branch("alpha"), remote("origin/work"), tag("v1")],
    states("work", [{ name: "work", upstream: { name: "origin/work", ahead: 1, behind: 0 } }]), ["origin/work", "alpha", "v1"]],
])("%s", (_, refs, refStates, expected) => {
  expect(refLabels(refs, refStates).map(name)).toEqual(expected)
})

test("a label carries its branch's upstream and base", () => {
  const upstream = { name: "origin/topic", ahead: 2, behind: 1 }
  const [label] = refLabels([branch("topic")], states(null, [{ name: "topic", upstream, base: UNMERGED }]))
  expect(label).toEqual({ ref: branch("topic"), twin: null, upstream, base: UNMERGED, mergedBy: null })
})

const SQUASHED: GraphRequest = {
  repo: { host: "github.com", repo: "team/app", sigil: "#" },
  request: { ...REQUEST, number: 123, state: "merged", draft: true },
}

test("a merged request at an unmerged branch's tip marks it merged by that request, and leaves a merged branch alone", () => {
  const [unmerged, merged] = refLabels([branch("squashed"), branch("done")], states(null, [{ name: "squashed", base: UNMERGED }, { name: "done", base: MERGED }]), SQUASHED)
  expect([unmerged!.mergedBy, merged!.mergedBy]).toEqual([SQUASHED, null])
  expect([unmerged, merged].map(label => isMerged(label!))).toEqual([true, true])
  expect(labelTitle(unmerged!, "main")).toBe("squashed\nMerged by #123")
  expect(requestTitle(SQUASHED)).toBe(`${REQUEST.title}\nDraft\ngithub.com/team/app`)
})

test("a remote branch carries its base, and a tag none", () => {
  const labels = refLabels([remote("origin/done"), tag("origin/done")], states(null, [{ name: "origin/done", kind: "remote", base: MERGED }]))
  expect(labels.map(label => label.base)).toEqual([MERGED, null])
})

test.each<[number, string]>([
  [0, "0"],
  [MAX_DIVERGENCE, String(MAX_DIVERGENCE)],
  [MAX_DIVERGENCE + 1, `${MAX_DIVERGENCE}+`],
])("a count of %p reads %p", (count, expected) => {
  expect(commitCount(count)).toBe(expected)
})

test.each<[BaseState, string]>([
  [MERGED, "Merged into main"],
  [UNMERGED, "3 ahead of main"],
  [ORPHANED, "No common history with main"],
])("%p reads %p", (base, expected) => {
  expect(baseText(base, "main")).toBe(expected)
})

test("a label's title names its refs, then its divergence, then its base", () => {
  const label: Label = { ref: branch("topic"), twin: remote("origin/topic"), upstream: { name: "origin/topic", ahead: 0, behind: 0 }, base: MERGED, mergedBy: null }
  expect(labelTitle(label, "main")).toBe("topic and origin/topic\nMerged into main")
  expect(labelTitle({ ...label, twin: null, upstream: { name: "origin/topic", ahead: 2, behind: MAX_DIVERGENCE + 1 } }, null))
    .toBe(`topic\n2 ahead of, ${MAX_DIVERGENCE}+ behind origin/topic`)
})

test.each<[string, string[], [string, string] | null]>([
  ["origin/topic", ["origin"], ["origin", "topic"]],
  ["origin/fork/topic", ["origin", "origin/fork"], ["origin/fork", "topic"]],
  ["origin/topic", ["origin", "origin/fork"], ["origin", "topic"]],
  ["origin/", ["origin"], null],
  ["upstream/topic", ["origin"], null],
])("%p among %p splits as %p", (name, remotes, expected) => {
  expect(splitRemoteBranch(name, remotes)).toEqual(expected)
})
