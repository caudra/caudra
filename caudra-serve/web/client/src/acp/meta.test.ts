import { RequestError } from "@agentclientprotocol/sdk"
import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import refusals from "@/spaces/fixtures/refusals.json"
import { failure } from "@/store/chat-runtime"

import { signInRefusal, subagentReport, turnNotice, type SignInRefusal } from "./meta"

const NESTED = JSON.parse(readFileSync(new URL("../../../src/acp/fixtures/subagent-spawned-nested.json", import.meta.url), "utf8")).params
const STARTED_SECONDS = 1_763_020_800
const AUTH_REQUIRED = -32000
const INTERNAL_ERROR = -32603
const REFUSED = { kind: "signInRefused", provider: "anthropic", providerAccount: "work", renewable: true }

test("a nested child's spawned names the delegating child's session and its start in milliseconds", () => {
  expect(subagentReport(NESTED)).toMatchObject({ parentSessionId: "s1/task_a", parentToolCallId: "call_9", startedAt: STARTED_SECONDS * 1000 })
})

test.each<[string, unknown]>([
  ["absent", undefined],
  ["negative", -1],
  ["fractional", 1.5],
  ["a string", "1763020800"],
])("a start that is %s reads as unknown", (_name, startedAt) => {
  expect(subagentReport({ ...NESTED, startedAt })?.startedAt).toBeUndefined()
})

test.each<[string, { code: number; data?: unknown }, SignInRefusal | undefined]>([
  ["a stored account", { code: AUTH_REQUIRED, data: REFUSED }, { account: { provider: "anthropic", name: "work", renewable: true } }],
  ["an account the hub lends", { code: AUTH_REQUIRED, data: { ...REFUSED, providerAccount: "work (hub)", hubProviderAccount: "work" } }, { account: { provider: "anthropic", name: "work (hub)", hubName: "work", renewable: true } }],
  ["an environment key", { code: AUTH_REQUIRED, data: { ...REFUSED, renewable: false } }, { account: { provider: "anthropic", name: "work", renewable: false } }],
  ["no account", { code: AUTH_REQUIRED, data: { details: "Sign in" } }, { account: null }],
  ["another failure", { code: INTERNAL_ERROR, data: REFUSED }, undefined],
])("a refused sign-in that names %s reads the same from an answer and a notice", (_name, error, refusal) => {
  expect(signInRefusal(error)).toEqual(refusal)
  expect(turnNotice({ sessionId: "s1", error: { ...error, message: "refused" } })?.signInRefused).toEqual(refusal)
})

const [BLOCKED] = refusals
const LIMIT_REFUSED = { details: "refused", kind: "limitRefused", refusal: BLOCKED }

test.each<[string, unknown, unknown]>([
  ["what a limit refused", LIMIT_REFUSED, BLOCKED],
  ["a refusal this page does not know", { ...LIMIT_REFUSED, refusal: { refusal: "future_reason" } }, undefined],
  ["another kind of error", { ...LIMIT_REFUSED, kind: "providerFailed" }, undefined],
  ["nothing", undefined, undefined],
])("the error of a turn that names %s reads the same from an answer and a notice", (_name, data, refusal) => {
  expect(failure(new RequestError(INTERNAL_ERROR, "refused", data)).limitRefused as unknown).toEqual(refusal)
  expect(turnNotice({ sessionId: "s1", error: { code: INTERNAL_ERROR, message: "refused", data } })?.limitRefused as unknown).toEqual(refusal)
})
