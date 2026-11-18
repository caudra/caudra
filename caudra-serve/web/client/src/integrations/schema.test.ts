import { expect, test } from "bun:test"
import { SignedOut } from "@/store/shell"
import { integrationsClient } from "./client"
import { IntegrationError, detailSchema, integrationsSchema, errorSchema, checkSchema, fileRevisionsSchema, threadSchema, capabilitiesSchema, searchResultSchema, viewedSchema, repositoriesSchema } from "./schema"
import { HOST, REPO, TIME, CONNECTION, DESCRIPTOR, DETAIL, REQUEST } from "#web/integrations/testing"

test("parses descriptors, connections and details without losing fields", () => {
  const catalog = { integrations: [DESCRIPTOR], connections: [CONNECTION] }
  expect(integrationsSchema.parse(catalog)).toEqual(catalog)
  const { cli_name: _cli, fixed_host: _host, capabilities, ...older } = DESCRIPTOR
  const { comment_ranges: _ranges, ...olderCapabilities } = capabilities
  expect(integrationsSchema.parse({ ...catalog, integrations: [{ ...older, capabilities: olderCapabilities }] }).integrations[0]).toEqual(DESCRIPTOR)
  const fixed = { ...DESCRIPTOR, fixed_host: HOST, capabilities: { ...capabilities, comment_ranges: false } }
  expect(integrationsSchema.parse({ ...catalog, integrations: [fixed] }).integrations[0]).toEqual(fixed)
  expect(detailSchema.parse(DETAIL)).toEqual(DETAIL)
  expect(detailSchema.safeParse({ ...DETAIL, created_at: "yesterday" }).success).toBe(false)
  expect(detailSchema.safeParse({ ...DETAIL, permissions: { comment: true } }).success).toBe(false)
  expect(integrationsSchema.parse({ ...catalog, connections: [{ ...CONNECTION, token: "must-not-retain" }] }).connections[0]).not.toHaveProperty("token")
})

test.each(["not_connected", "unauthorized", "forbidden", "not_found", "rate_limited", "unreachable", "unsupported", "invalid", "conflict", "failed"])("parses %s errors", reason => {
  expect(errorSchema.parse({ error: "Service refused the request.", reason, retry_at: reason === "rate_limited" ? TIME : null }).reason).toBe(reason)
})

test("accepts nullable read results and rejects unknown check conclusions", () => {
  const check = { name: "Build", status: "queued" as const, conclusion: null, url: null, started_at: null, completed_at: null, summary: null }
  expect(checkSchema.parse(check)).toEqual(check)
  expect(checkSchema.safeParse({ ...check, conclusion: "unknown" }).success).toBe(false)
  const revisions = { path: "image.png", old: null, new: null, binary: true, too_large: false }
  expect(fileRevisionsSchema.parse(revisions)).toEqual({ ...revisions, old_size: null, new_size: null })
  expect(fileRevisionsSchema.parse({ ...revisions, old_size: 0, new_size: 123 })).toMatchObject({ old_size: 0, new_size: 123 })
  expect(fileRevisionsSchema.safeParse({ ...revisions, new_size: -1 }).success).toBe(false)
  expect(threadSchema.parse({ id: "thread", path: "a.ts", line: null, start_line: null, side: "new", resolved: false, outdated: true, can_resolve: false, can_reply: true, comments: [] }).outdated).toBe(true)
})

test("hub requests encode query values and read the current bearer token", async () => {
  let token = "first"
  const requests: { path: string; authorization: string | null }[] = []
  const client = integrationsClient({ token: () => token, fetch: async (path, init) => {
    requests.push({ path, authorization: new Headers(init?.headers).get("authorization") })
    return Response.json({ items: [], next_cursor: null })
  } })
  await client.changeRequests({ host: HOST, repo: REPO }, { state: "all", branch: "feature/a & b", cursor: "next?" })
  token = "second"
  await client.changeRequests({ host: HOST, repo: REPO })
  expect(requests[0]).toEqual({ path: `/api/integrations/change-requests?host=${HOST}&repo=team%2Fproject&state=all&branch=feature%2Fa+%26+b&cursor=next%3F`, authorization: "Bearer first" })
  expect(requests[1]?.authorization).toBe("Bearer second")
})

test("a refused service token is an integration error, not a sign-out", async () => {
  const client = integrationsClient({ token: () => "device", fetch: async () => Response.json({ error: "Token expired.", reason: "unauthorized", retry_at: null }, { status: 403 }) })
  const error = await client.list().catch(error => error)
  expect(error).toBeInstanceOf(IntegrationError)
  expect(error.reason).toBe("unauthorized")
  expect(error.message).toBe("Token expired.")
})

test("a refused browser credential signs out", async () => {
  const client = integrationsClient({ token: () => "device", fetch: async () => new Response(null, { status: 401 }) })
  expect(await client.list().catch(error => error)).toBeInstanceOf(SignedOut)
})

test("connection routes use exact methods, bodies and opaque ids", async () => {
  const requests: { path: string; method: string; body: unknown }[] = []
  const client = integrationsClient({ token: () => null, fetch: async (path, init) => {
    requests.push({ path, method: init?.method ?? "GET", body: init?.body ? JSON.parse(String(init.body)) : null })
    return init?.method === "DELETE" ? new Response(null, { status: 204 }) : Response.json(CONNECTION)
  } })
  const body = { integration: DESCRIPTOR.id, host: HOST, source: "cli" as const, fields: {} }
  await client.connect(body)
  await client.probe("id/with space")
  await client.disconnect("id/with space")
  expect(requests).toEqual([
    { path: "/api/integrations/connections", method: "POST", body },
    { path: "/api/integrations/connections/id%2Fwith%20space/probe", method: "POST", body: {} },
    { path: "/api/integrations/connections/id%2Fwith%20space", method: "DELETE", body: null },
  ])
})

const REACTIONS = [{ reaction: "thumbs_up" as const, count: 2, viewer_reacted: true, users: ["alex", "sam"] }]

test("parses the capabilities a code host describes as data", () => {
  const capabilities = {
    ...DESCRIPTOR.capabilities, reactions: true, viewed_files: "host" as const, update_methods: ["merge" as const, "rebase" as const],
    reference_sigils: [{ sigil: "#", kinds: ["issue" as const, "change_request" as const] }],
    autolinks: [{ form: "number" as const, sigil: "#", kinds: ["issue" as const, "change_request" as const], url: "https://{host}/{repo}/issues/{number}" }],
    change_request_templates: { files: [".forge/request_template.md"], directories: [".forge/REQUEST_TEMPLATE"], preferred: null },
  }
  expect(capabilitiesSchema.parse(capabilities)).toEqual(capabilities)
  expect(capabilitiesSchema.safeParse({ ...capabilities, viewed_files: "browser" }).success).toBe(false)
})

test("parses review extras and fills them in for an answer without them", () => {
  const detail = {
    ...DETAIL, labels: [{ name: "bug", color: "d73a4a", description: null }], reactions: REACTIONS,
    reviewers: [{ login: "sam", name: null, team: false, outcome: "approved" as const }, { login: "team/core", name: null, team: true, outcome: "requested" as const }],
    viewer: { ...DETAIL.viewer, can_triage: true, is_author: true }, auto_merge: { method: "squash" as const, enabled_by: null }, behind_by: 3,
    comments_list: [{ id: "comment", author: null, body: "Hi", created_at: TIME, updated_at: TIME, url: null, can_edit: true, reactions: REACTIONS }],
  }
  expect(detailSchema.parse(detail)).toEqual(detail)
  const { labels: _labels, viewer: _viewer, reactions: _reactions, reviewers: _reviewers, ...older } = DETAIL
  expect(detailSchema.parse(older)).toEqual(DETAIL)
  expect(detailSchema.safeParse({ ...detail, reactions: [{ ...REACTIONS[0], reaction: "party" }] }).success).toBe(false)
})

test("parses search results, viewed marks and repositories", () => {
  const result = {
    entries: [{ ...REQUEST, repo: REPO, review_requested: true }],
    errors_by_repo: { "team/gone": { error: "Not found", reason: "not_found" as const, retry_at: null } }, cursor: null,
  }
  expect(searchResultSchema.parse(result)).toEqual({ ...result, entries: [{ ...result.entries[0]!, mergeable: null }] })
  expect(searchResultSchema.parse({ ...result, entries: [{ ...result.entries[0], mergeable: "conflicted" }] }).entries[0]?.mergeable).toBe("conflicted")
  expect(viewedSchema.parse({ items: [{ path: "a.ts", state: "dismissed" }] }).items[0]?.state).toBe("dismissed")
  expect(viewedSchema.safeParse({ items: [{ path: "a.ts", state: "seen" }] }).success).toBe(false)
  const repositories = { items: [{ path: REPO, description: null, private: true, url: `https://${HOST}/${REPO}`, clone_urls: { https: `https://${HOST}/${REPO}.git`, ssh: null }, default_branch: null, updated_at: TIME }], next_cursor: null }
  expect(repositoriesSchema.parse(repositories)).toEqual(repositories)
})

test("gap routes use exact methods, paths and bodies", async () => {
  const requests: { path: string; method: string; body: unknown }[] = []
  const client = integrationsClient({ token: () => null, fetch: async (path, init) => {
    requests.push({ path, method: init?.method ?? "GET", body: init?.body ? JSON.parse(String(init.body)) : null })
    return new Response(null, { status: 204 })
  } })
  const ref = { host: HOST, repo: REPO, number: 12 }
  const query = `host=${HOST}&repo=team%2Fproject`
  await client.edit(ref, { title: "New title", body: null })
  await client.deleteComment(ref, "IC/1")
  await client.react(ref, { subject: null, reaction: "rocket", on: true })
  await client.setReviewers(ref, { add: [{ login: "team/core", team: true }], remove: [] })
  await client.setLabels(ref, { add: ["bug"], remove: [] })
  await client.updateBranch(ref, { method: "rebase", expected_head_sha: "abc123" })
  await client.deleteBranch(ref, "abc123")
  await client.setAutoMerge(ref, { method: null, expected_head_sha: "abc123" })
  await client.approveWorkflows(ref, "abc123")
  await client.setViewed(ref, ["a.ts"], true)
  expect(requests).toEqual([
    { path: `/api/integrations/change-requests/12?${query}`, method: "PATCH", body: { title: "New title", body: null } },
    { path: `/api/integrations/change-requests/12/comments/IC%2F1?${query}`, method: "DELETE", body: null },
    { path: `/api/integrations/change-requests/12/reactions?${query}`, method: "PUT", body: { subject: null, reaction: "rocket", on: true } },
    { path: `/api/integrations/change-requests/12/reviewers?${query}`, method: "POST", body: { add: [{ login: "team/core", team: true }], remove: [] } },
    { path: `/api/integrations/change-requests/12/labels?${query}`, method: "POST", body: { add: ["bug"], remove: [] } },
    { path: `/api/integrations/change-requests/12/update-branch?${query}`, method: "POST", body: { method: "rebase", expected_head_sha: "abc123" } },
    { path: `/api/integrations/change-requests/12/branch?${query}&expected_head_sha=abc123`, method: "DELETE", body: null },
    { path: `/api/integrations/change-requests/12/auto-merge?${query}`, method: "PUT", body: { method: null, expected_head_sha: "abc123" } },
    { path: `/api/integrations/change-requests/12/approve-workflows?${query}`, method: "POST", body: { expected_head_sha: "abc123" } },
    { path: `/api/integrations/change-requests/12/viewed?${query}`, method: "PUT", body: { paths: ["a.ts"], viewed: true } },
  ])
})
