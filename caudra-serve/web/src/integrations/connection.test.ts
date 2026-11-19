import { expect, test } from "bun:test"
import { tabId } from "@/center/model"
import { integrationsClient } from "@/integrations/client"
import { connectionForHost, descriptorForHost, normalizeHost, sameHost } from "@/integrations/connection"
import { CONNECTION, DESCRIPTOR, HOST, REQUEST } from "./testing"

test("connection matching folds host case without discarding the port", () => {
  const catalog = { integrations: [DESCRIPTOR], connections: [CONNECTION, { ...CONNECTION, id: "port", host: `${HOST}:8443` }] }
  expect(normalizeHost(` ${HOST.toUpperCase()}:8443 `)).toBe(`${HOST}:8443`)
  expect(connectionForHost(catalog, HOST.toUpperCase())?.id).toBe(CONNECTION.id)
  expect(connectionForHost(catalog, `${HOST.toUpperCase()}:8443`)?.id).toBe("port")
  expect(connectionForHost(catalog, `${HOST}:443`)).toBeUndefined()
  expect(descriptorForHost(catalog, HOST.toUpperCase())).toBe(DESCRIPTOR)
  expect(sameHost(null, undefined)).toBe(false)
})

test("nested repository paths are opaque in hub URLs and tab ids", async () => {
  const repo = "group/sub/project"
  const paths: string[] = []
  const client = integrationsClient({ token: () => null, fetch: async path => { paths.push(path); return Response.json({ items: [REQUEST], next_cursor: null }) } })
  await client.changeRequests({ host: `${HOST}:8443`, repo }, { branch: "feature", state: "all" })
  expect(new URL(paths[0]!, "http://localhost").searchParams.get("repo")).toBe(repo)
  expect(paths[0]).toContain("group%2Fsub%2Fproject")
  expect(tabId({ kind: "change-request", host: `${HOST}:8443`, repo, number: 7 })).toContain("group%2Fsub%2Fproject/7")
})
