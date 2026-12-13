import { expect, test } from "bun:test"

import { SELF_NODE } from "@/lib/node"
import { NESTED_USAGE_VERSION, NO_ACCOUNT_USAGE_VERSION, OlderUsageVersion, USAGE_VERSION, usageClient, type UsageParams } from "@/usage/api"
import { report } from "@/usage/fixture"

const PARAMS: UsageParams = { from: null, to: 0, tz: "UTC", step: "day", split: "provider", filters: {} }
const STORAGE = { getItem: () => "token", setItem: () => {}, removeItem: () => {} }

function answering(version: number) {
  const sent: Headers[] = []
  const client = usageClient(async (_, init) => {
    sent.push(new Headers(init?.headers))
    return Response.json({ ...report(), version })
  }, STORAGE)
  return { client, sent }
}

test.each([USAGE_VERSION, NESTED_USAGE_VERSION, NO_ACCOUNT_USAGE_VERSION])("a report asks for nested and no-account rows and reads version %d", async (version) => {
  const { client, sent } = answering(version)

  const read = await client.report(SELF_NODE, PARAMS)

  expect<number>(read.version).toBe(version)
  expect(sent[0]?.get("X-Caudra-Usage-Version")).toBe(String(NO_ACCOUNT_USAGE_VERSION))
})

test("a report from a node older than the usage version reads as an older node", async () => {
  const { client } = answering(USAGE_VERSION - 1)

  await expect(client.report(SELF_NODE, PARAMS)).rejects.toBeInstanceOf(OlderUsageVersion)
})
