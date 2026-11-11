import { z } from "zod"
import { SignedOut, UNAUTHORIZED } from "@/store/shell"
import { changeRequestSchema, changeRequestsSchema, checksSchema, commentSchema, connectionSchema, detailSchema, errorSchema, filesSchema, fileRevisionsSchema, integrationsSchema, issueDetailSchema, issuesSchema, repositorySchema, reviewSchema, threadsSchema, IntegrationError, type Connect, type CreateChangeRequest, type MergeInput, type Repo, type RequestRef, type RequestState, type ReviewInput } from "./schema"

type Options = { token: () => string | null; fetch?: (path: string, init?: RequestInit) => Promise<Response> }
type Query = Record<string, string | number | undefined>
const PREFIX = "/api/integrations"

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
      throw new Error(body || `${response.status} ${response.statusText}`)
    }
    return response
  }
  const read = async <T>(schema: z.ZodType<T>, suffix: string, query?: Query) => schema.parse(await (await request(suffix, query)).json())
  const post = (suffix: string, body: unknown = {}) => request(suffix, {}, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })
  const connectionPath = (id: string) => `/connections/${encodeURIComponent(id)}`
  const requestPath = ({ number }: RequestRef, suffix = "") => `/change-requests/${number}${suffix}`
  const repoQuery = ({ host, repo }: Repo) => ({ host, repo })
  const write = (ref: RequestRef, suffix: string, body: unknown, method = "POST") => request(requestPath(ref, suffix), repoQuery(ref), {
    method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
  })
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
  }
}
