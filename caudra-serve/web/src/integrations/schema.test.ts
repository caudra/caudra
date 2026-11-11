import { expect, test } from "bun:test"
import { SignedOut } from "@/store/shell"
import { integrationsClient } from "./client"
import { IntegrationError, detailSchema, integrationsSchema, errorSchema, checkSchema, fileRevisionsSchema, threadSchema } from "./schema"
import { HOST, REPO, TIME, CONNECTION, DESCRIPTOR, DETAIL } from "./testing"

test("parses descriptors, connections and details without losing fields", () => {
  const catalog = { integrations: [DESCRIPTOR], connections: [CONNECTION] }
  expect(integrationsSchema.parse(catalog)).toEqual(catalog)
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
  expect(fileRevisionsSchema.parse({ path: "image.png", old: null, new: null, binary: true, too_large: false }).binary).toBe(true)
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
