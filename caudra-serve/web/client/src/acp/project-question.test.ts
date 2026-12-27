import { RequestError } from "@agentclientprotocol/sdk"
import { expect, test } from "bun:test"

import type { ProjectQuestion } from "@/acp/project-question"
import { failure } from "@/store/chat-runtime"

const INVALID_PARAMS = -32602
const TEXT = 'this folder looks like the project "portal" in "Client"'
const QUESTION: ProjectQuestion = { kind: "confirmProject", folder: "/work/portal", localId: "/work/portal/.git", project: { id: "prj_1", name: "portal" }, space: { id: "spc_1", path: "Client" }, otherwise: { id: "spc_2", path: "Release" } }

test("a refused start says what the server asks about its folder", () => {
  expect(failure(new RequestError(INVALID_PARAMS, TEXT, { details: TEXT, ...QUESTION }))).toEqual({ message: TEXT, code: INVALID_PARAMS, kind: QUESTION.kind, details: TEXT, confirmProject: QUESTION })
})

test.each<[string, unknown]>([
  ["is refused for another reason", { ...QUESTION, kind: "signInRefused" }],
  ["names no project", { ...QUESTION, project: undefined }],
  ["says nothing more", undefined],
])("a start that %s asks nothing", (_, data) => {
  expect(failure(new RequestError(INVALID_PARAMS, TEXT, data))).not.toHaveProperty("confirmProject")
})
