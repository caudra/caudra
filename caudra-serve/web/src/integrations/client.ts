import { z } from "zod"
import { SignedOut, UNAUTHORIZED } from "@/store/shell"
import { changeRequestsSchema, checksSchema, connectionSchema, detailSchema, errorSchema, filesSchema, fileRevisionsSchema, integrationsSchema, threadsSchema, IntegrationError, type Connect, type Repo, type RequestRef } from "./schema"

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
  return {
    list: () => read(integrationsSchema, ""),
    connect: async (body: Connect) => connectionSchema.parse(await (await post("/connections", body)).json()),
    disconnect: async (id: string) => { await request(connectionPath(id), {}, { method: "DELETE" }) },
    probe: async (id: string) => connectionSchema.parse(await (await post(`${connectionPath(id)}/probe`)).json()),
    changeRequests: (repo: Repo, query: { state?: "open" | "closed" | "all"; branch?: string; cursor?: string } = {}) => read(changeRequestsSchema, "/change-requests", { ...repoQuery(repo), ...query }),
    detail: (ref: RequestRef) => read(detailSchema, requestPath(ref), repoQuery(ref)),
    checks: (ref: RequestRef) => read(checksSchema, requestPath(ref, "/checks"), repoQuery(ref)),
    files: (ref: RequestRef) => read(filesSchema, requestPath(ref, "/files"), repoQuery(ref)),
    file: (ref: RequestRef, path: string) => read(fileRevisionsSchema, requestPath(ref, "/file"), { ...repoQuery(ref), path }),
    threads: (ref: RequestRef) => read(threadsSchema, requestPath(ref, "/threads"), repoQuery(ref)),
  }
}
