import { z } from "zod"
import { SignedOut, UNAUTHORIZED } from "@/store/shell"
import { Refused } from "@/lib/api"
import {
  changeRequestSchema, changeRequestsSchema, checkoutSourceSchema, checksSchema, commentSchema, connectionSchema, detailSchema, errorSchema, filesSchema, fileRevisionsSchema,
  integrationsSchema, issueDetailSchema, issuesSchema, labelsSchema, mentionsSchema, ownersSchema, participantsSchema, referencesSchema, repositoriesSchema,
  repositorySchema, repositorySummarySchema, reviewSchema, searchResultSchema, statsSchema, threadsSchema, viewedSchema, IntegrationError,
  type AutoMergeInput, type BranchUpdateInput, type ChangeRef, type Connect, type CreateChangeRequest, type EditInput, type LabelsInput, type MergeInput,
  type NewRepository, type ReactionInput, type Repo, type RequestRef, type RequestState, type ReviewersInput, type ReviewInput, type SearchQuery,
} from "./schema"

type Options = { token: () => string | null; fetch?: (path: string, init?: RequestInit) => Promise<Response> }
type Query = Record<string, string | number | undefined>
const PREFIX = "/api/integrations"

export function branchRequests(client: Pick<ReturnType<typeof integrationsClient>, "changeRequests">, repo: Repo, branch: string) {
  return client.changeRequests(repo, { branch, state: "all" })
}

export function integrationsClient(options: Options) {
  const fetch = options.fetch ?? globalThis.fetch.bind(globalThis)
  async function request(suffix: string, query: Query = {}, init: RequestInit = {}) {
    const parameters = new URLSearchParams()
    for (const [key, value] of Object.entries(query)) if (value !== undefined) parameters.set(key, String(value))
    const headers = new Headers(init.headers)
    const token = options.token()
    if (token) headers.set("Authorization", `Bearer ${token}`)
    const response = await fetch(`${PREFIX}${suffix}${parameters.size ? `?${parameters}` : ""}`, { ...init, headers })
    if (response.status === UNAUTHORIZED) throw new SignedOut()
    if (!response.ok) {
      const body = await response.text()
      let parsed: unknown
      try { parsed = JSON.parse(body) } catch {}
      const error = errorSchema.safeParse(parsed)
      if (error.success) throw new IntegrationError(error.data)
      throw new Refused(body || `${response.status} ${response.statusText}`, response.status)
    }
    return response
  }
  const read = async <T>(schema: z.ZodType<T>, suffix: string, query?: Query) => schema.parse(await (await request(suffix, query)).json())
  const post = (suffix: string, body: unknown = {}) => request(suffix, {}, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })
  const connectionPath = (id: string) => `/connections/${encodeURIComponent(id)}`
  const requestPath = ({ number }: RequestRef, suffix = "") => `/change-requests/${number}${suffix}`
  const repoQuery = ({ host, repo }: Repo) => ({ host, repo })
  const send = (suffix: string, query: Query, body: unknown, method = "POST") => request(suffix, query, {
    method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
  })
  const write = (ref: RequestRef, suffix: string, body: unknown, method = "POST") => send(requestPath(ref, suffix), repoQuery(ref), body, method)
  const commentPath = (comment: string) => `/comments/${encodeURIComponent(comment)}`
  return {
    list: () => read(integrationsSchema, ""),
    issues: (connection: string, query: { query: string; repo?: string; cursor?: string }) => read(issuesSchema, "/issues", { connection, ...query }),
    issue: (connection: string, key: string, repo?: string) => read(issueDetailSchema, `/issues/${encodeURIComponent(key)}`, { connection, repo }),
    connect: async (body: Connect) => connectionSchema.parse(await (await post("/connections", body)).json()),
    disconnect: async (id: string) => { await request(connectionPath(id), {}, { method: "DELETE" }) },
    probe: async (id: string) => connectionSchema.parse(await (await post(`${connectionPath(id)}/probe`)).json()),
    changeRequests: (repo: Repo, query: { state?: "open" | "closed" | "all"; branch?: string; cursor?: string } = {}) => read(changeRequestsSchema, "/change-requests", { ...repoQuery(repo), ...query }),
    repository: (repo: Repo) => read(repositorySchema, "/repository", repoQuery(repo)),
    createChangeRequest: async (repo: Repo, body: CreateChangeRequest) => changeRequestSchema.parse(await (await request("/change-requests", repoQuery(repo), { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })).json()),
    detail: (ref: RequestRef) => read(detailSchema, requestPath(ref), repoQuery(ref)),
    checks: (ref: RequestRef) => read(checksSchema, requestPath(ref, "/checks"), repoQuery(ref)),
    files: (ref: RequestRef) => read(filesSchema, requestPath(ref, "/files"), repoQuery(ref)),
    file: (ref: RequestRef, path: string) => read(fileRevisionsSchema, requestPath(ref, "/file"), { ...repoQuery(ref), path }),
    threads: (ref: RequestRef) => read(threadsSchema, requestPath(ref, "/threads"), repoQuery(ref)),
    comment: async (ref: RequestRef, body: string) => commentSchema.parse(await (await write(ref, "/comments", { body })).json()),
    reply: async (ref: RequestRef, thread: string, body: string) => commentSchema.parse(await (await write(ref, `/threads/${encodeURIComponent(thread)}/replies`, { body })).json()),
    resolve: async (ref: RequestRef, thread: string, resolved: boolean) => { await write(ref, `/threads/${encodeURIComponent(thread)}/resolved`, { resolved }, "PUT") },
    review: async (ref: RequestRef, body: ReviewInput) => reviewSchema.parse(await (await write(ref, "/reviews", body)).json()),
    merge: async (ref: RequestRef, body: MergeInput) => { await write(ref, "/merge", body) },
    state: async (ref: RequestRef, state: RequestState) => { await write(ref, "/state", { state }, "PUT") },
    edit: async (ref: RequestRef, body: EditInput) => { await write(ref, "", body, "PATCH") },
    editComment: async (ref: RequestRef, comment: string, body: string) => commentSchema.parse(await (await write(ref, commentPath(comment), { body }, "PATCH")).json()),
    deleteComment: async (ref: RequestRef, comment: string) => { await request(requestPath(ref, commentPath(comment)), repoQuery(ref), { method: "DELETE" }) },
    react: async (ref: RequestRef, body: ReactionInput) => { await write(ref, "/reactions", body, "PUT") },
    reviewerCandidates: (ref: RequestRef, query: string) => read(participantsSchema, requestPath(ref, "/reviewer-candidates"), { ...repoQuery(ref), query }),
    setReviewers: async (ref: RequestRef, body: ReviewersInput) => { await write(ref, "/reviewers", body) },
    labels: (repo: Repo) => read(labelsSchema, "/labels", repoQuery(repo)),
    setLabels: async (ref: RequestRef, body: LabelsInput) => { await write(ref, "/labels", body) },
    updateBranch: async (ref: RequestRef, body: BranchUpdateInput) => { await write(ref, "/update-branch", body) },
    deleteBranch: async (ref: RequestRef, expectedHeadSha: string) => { await request(requestPath(ref, "/branch"), { ...repoQuery(ref), expected_head_sha: expectedHeadSha }, { method: "DELETE" }) },
    setAutoMerge: async (ref: RequestRef, body: AutoMergeInput) => { await write(ref, "/auto-merge", body, "PUT") },
    revert: async (ref: RequestRef) => changeRequestSchema.parse(await (await write(ref, "/revert", {})).json()),
    approveWorkflows: async (ref: RequestRef, expectedHeadSha: string) => { await write(ref, "/approve-workflows", { expected_head_sha: expectedHeadSha }) },
    viewed: (ref: RequestRef) => read(viewedSchema, requestPath(ref, "/viewed"), repoQuery(ref)),
    setViewed: async (ref: RequestRef, paths: string[], viewed: boolean) => { await write(ref, "/viewed", { paths, viewed }, "PUT") },
    checkoutSource: (ref: RequestRef) => read(checkoutSourceSchema, requestPath(ref, "/checkout-source"), repoQuery(ref)),
    search: async (host: string, query: SearchQuery) => searchResultSchema.parse(await (await send("/change-requests/search", { host }, query)).json()),
    stats: async (host: string, items: ChangeRef[]) => statsSchema.parse(await (await send("/change-requests/stats", { host }, { items })).json()),
    references: (repo: Repo, sigil: string, query: string) => read(referencesSchema, "/references", { ...repoQuery(repo), sigil, query }),
    mentions: (repo: Repo, query: string) => read(mentionsSchema, "/mentions", { ...repoQuery(repo), query }),
    repositories: (connection: string, query: { query: string; cursor?: string }) => read(repositoriesSchema, "/repositories", { connection, ...query }),
    owners: (connection: string) => read(ownersSchema, "/repositories/owners", { connection }),
    createRepository: async (connection: string, body: NewRepository) => repositorySummarySchema.parse(await (await send("/repositories", { connection }, body)).json()),
  }
}
