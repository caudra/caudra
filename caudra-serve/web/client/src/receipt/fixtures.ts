import list from "../../../e2e/fixtures/integrations/post_api.github.com_graphql_ChangeRequestList_head-feature.json"
import runs from "../../../e2e/fixtures/integrations/get_api.github.com_repos_octo_hello_commits_c0ffee0000000000000000000000000000000007_check-runs_per_page_100_page_1.json"
import { integrationsClient } from "@/integrations/client"
import { checkSchema, detailSchema } from "@/integrations/schema"
import type { Checkout } from "@/receipt/review"

export type Scenario = "green" | "dirty" | "moved" | "ambiguous" | "no remote" | "failed" | "not run" | "unknown" | "old checks" | "unverified" | "local behind" | "no hub" | "signed out" | "offline" | "not connected" | "rate limited"
export const RETRY_AT = "2026-11-19T18:00:00Z"

export function receiptFixture(scenario: Scenario) {
  const row = list.body.data.repository.pullRequests.nodes[0]
  const checks = runs.body.check_runs.map(run => checkSchema.parse({ ...run, conclusion: scenario === "failed" ? "failure" : run.conclusion, url: run.html_url, summary: run.output.summary }))
  const pr = detailSchema.parse({
    ...row, author: null, state: row.state.toLowerCase(), draft: row.isDraft, head_ref: row.headRefName, head_sha: row.headRefOid, base_ref: row.baseRefName,
    created_at: row.createdAt, updated_at: row.updatedAt, changed_files: row.changedFiles, comments: row.comments.totalCount, labels: [],
    review_decision: row.reviewDecision.toLowerCase(), checks: scenario === "not run" ? null : scenario === "failed" ? "failure" : "success",
    body: "", mergeable: "unknown", comments_list: [], reviews: [], permissions: { comment: false, review: false, merge: false, resolve: false, close: false },
  })
  const path = "src/main.rs"
  const local: Checkout = { branch: row.headRefName, head: scenario === "local behind" ? "b".repeat(40) : row.headRefOid, remotes: scenario === "no remote" ? [] : ["origin"], upstream: { name: "origin/feature", ahead: 1, behind: 2, merge_base: null, tip: null }, status: {
    branch: row.headRefName, staged: [], conflicts: [], untracked: [], truncated: false, operation: null, unstaged: scenario === "dirty" || scenario === "no remote" ? [{ path, status: "M" }] : [],
    remote: scenario === "no remote" ? null : { host: new URL(row.url).host, path: "octo/hello" },
  } }
  const reads: string[] = []
  const forge = integrationsClient({ token: () => null, fetch: async (path, init) => {
    if (init?.method && init.method !== "GET") throw new Error(`Unexpected ${init.method}`)
    const url = new URL(path, row.url)
    reads.push(url.pathname)
    if (scenario === "offline") throw new TypeError("Network request failed")
    if (scenario === "no hub") return new Response(null, { status: 404 })
    if (scenario === "signed out") return new Response(null, { status: 401 })
    if (scenario === "not connected") return Response.json({ reason: "not_connected", error: "Missing connection", retry_at: null }, { status: 404 })
    if (url.pathname.endsWith("/change-requests") && url.searchParams.get("branch") === local.branch) return Response.json({ items: scenario === "ambiguous" ? [pr, { ...pr, number: pr.number + 1 }] : [pr], next_cursor: null })
    if (url.pathname.endsWith(`/${pr.number}/checks`)) return scenario === "unknown" ? new Response("Checks unavailable", { status: 503 }) : Response.json({ items: scenario === "not run" ? [] : checks, tested_sha: scenario === "unverified" ? undefined : scenario === "old checks" ? "a".repeat(40) : pr.head_sha })
    if (scenario === "rate limited") return Response.json({ reason: "rate_limited", error: "Limit reached", retry_at: RETRY_AT }, { status: 429 })
    if (url.pathname.endsWith(`/${pr.number}`)) return Response.json(scenario === "moved" ? { ...pr, head_sha: "b".repeat(40) } : pr)
    throw new Error(`Unexpected read: ${path}`)
  } })
  return { forge, pr, local, reads, checks, path }
}
