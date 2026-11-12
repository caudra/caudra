import { expect, test } from "bun:test"
import type { Project } from "@/projects/api"
import { CONNECTION, DESCRIPTOR, HOST, LATER, REPO, REQUEST, TIME } from "../testing"
import { collectRepositories, compareRows, DEFAULT_SEARCH_PREFERENCES, groupRows, readSearchPreferences, scopedRepositories, searchNoun, splitRepositories, type SearchRow } from "./search-model"

const CATALOG = { integrations: [DESCRIPTOR], connections: [CONNECTION] }
const PROJECT: Project = { id: "project", root: "/project", name: "Project", sessions: [], worktrees: [{ id: "main", root: "/project", branch: "main", main: true, sessions: [], remote: { host: HOST, path: REPO } }] }
const ROW: SearchRow = { ...REQUEST, host: HOST, repo: REPO, mergeable: null, review_requested: false }
const REPOS = collectRepositories([PROJECT], CATALOG)

test("repository collection deduplicates all checkouts, normalizes host case, retains ports and ignores unconnected hosts", () => {
  const hosts = [HOST.toUpperCase(), `${HOST}:8443`, "unconnected.test"]
  const projects = [PROJECT, { ...PROJECT, id: "peer", worktrees: hosts.map((host, index) => ({ ...PROJECT.worktrees![0]!, id: String(index), remote: { host, path: REPO } })) }]
  const repos = collectRepositories(projects, { ...CATALOG, connections: [...CATALOG.connections, { ...CONNECTION, id: "port", host: `${HOST}:8443` }] })
  expect(repos.map(({ host, repo }) => ({ host, repo }))).toEqual([{ host: HOST, repo: REPO }, { host: `${HOST}:8443`, repo: REPO }])
  expect(scopedRepositories(repos, { host: HOST.toUpperCase() })).toHaveLength(1)
  expect(collectRepositories([PROJECT], { ...CATALOG, connections: [] })).toEqual([])
  expect(collectRepositories([{ ...PROJECT, worktrees: [{ ...PROJECT.worktrees![0]!, remote: undefined }] }], CATALOG)).toEqual([])
})

test("request batches split each host at 100 repositories without losing any", () => {
  const repos = Array.from({ length: 201 }, (_, index) => ({ ...REPOS[0]!, repo: `team/${index}` }))
  const batches = splitRepositories([...repos, { ...repos[0]!, host: "other.test" }])
  expect(batches.map(batch => batch.repos.length)).toEqual([100, 100, 1, 1])
  expect(batches.flatMap(batch => batch.repos)).toHaveLength(202)
})

test("mixed descriptor nouns use a neutral name and preferences fall back on invalid stored data", () => {
  expect(searchNoun(REPOS)).toBe(DESCRIPTOR.capabilities.change_request_noun!)
  expect(searchNoun([...REPOS, { descriptor: { ...DESCRIPTOR, capabilities: { ...DESCRIPTOR.capabilities, change_request_noun: "merge request" } } }])).toBe("change request")
  for (const value of [null, "broken", "{}", '{"state":"all","sort":"newest","involvement":"unknown"}']) expect(readSearchPreferences(value)).toEqual(DEFAULT_SEARCH_PREFERENCES)
  const stored = { involvement: "reviewing", state: "merged", sort: "largest" } as const
  expect(readSearchPreferences(JSON.stringify(stored))).toEqual(stored)
})

test("authored takes precedence over requested review and groups retain separate host accounts", () => {
  const groups = groupRows([ROW, { ...ROW, number: 2, author: null, review_requested: true }, { ...ROW, number: 3, author: null }, { ...ROW, number: 4, review_requested: true }], REPOS, "updated")
  expect(groups.map(group => [group.name, group.rows.map(row => row.number)])).toEqual([["Authored", [12, 4]], ["Review requested", [2]], ["Others", [3]]])
})

test("readiness places approved passing entries first, smaller first, conflicts last and null mergeability as unknown", () => {
  const rows: SearchRow[] = [
    { ...ROW, number: 1, mergeable: "conflicted" }, { ...ROW, number: 2, state: "closed" },
    { ...ROW, number: 3, draft: true }, { ...ROW, number: 4, review_decision: null },
    { ...ROW, number: 5, additions: 20 }, { ...ROW, number: 6, additions: 1 },
  ]
  expect(rows.sort((a, b) => compareRows(a, b, "readiness", "Authored")).map(row => row.number)).toEqual([6, 5, 4, 3, 2, 1])
})

test("blocked-on-me sorts authored issues by action and review groups put open entries first", () => {
  const rows: SearchRow[] = [{ ...ROW, number: 1, draft: true }, { ...ROW, number: 2, checks: "failure" }, { ...ROW, number: 3, review_decision: "changes_requested" }, { ...ROW, number: 4, mergeable: "conflicted" }]
  expect(rows.sort((a, b) => compareRows(a, b, "blocked", "Authored")).map(row => row.number)).toEqual([4, 3, 2, 1])
  expect(compareRows({ ...ROW, state: "closed" }, ROW, "blocked", "Review requested")).toBeGreaterThan(0)
})

test("date and size sorts retain unknown sizes at the end", () => {
  const older = { ...ROW, created_at: TIME, updated_at: TIME, additions: 1 }
  const newer = { ...ROW, created_at: LATER, updated_at: LATER, additions: 20 }
  for (const sort of ["newest", "updated", "largest"] as const) expect(compareRows(older, newer, sort, "Others")).toBeGreaterThan(0)
  for (const sort of ["oldest", "smallest"] as const) expect(compareRows(older, newer, sort, "Others")).toBeLessThan(0)
  expect(compareRows({ ...ROW, additions: null }, newer, "largest", "Others")).toBeGreaterThan(0)
})
