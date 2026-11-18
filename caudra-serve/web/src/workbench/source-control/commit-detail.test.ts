import { expect, mock, test } from "bun:test"

import type { CommitDetail } from "@/workbench/schema"
import { commitDetail, knownCommitDetail, type Client } from "./commit-detail"

const ID = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3"
const DETAIL = { id: ID, summary: "Fix login" } as CommitDetail
const FAILURE = "no such commit"

test("a detail is known once its read finishes, and not before", async () => {
  const client = { commitDetail: mock(async () => DETAIL) } as unknown as Client
  expect(knownCommitDetail(client, ID)).toBeUndefined()

  const read = commitDetail(client, ID)
  expect(knownCommitDetail(client, ID)).toBeUndefined()
  await read
  expect(knownCommitDetail(client, ID)).toBe(DETAIL)
})

test("a read that failed leaves nothing known and is tried again", async () => {
  const commitDetailMock = mock(async () => { throw new Error(FAILURE) })
  const client = { commitDetail: commitDetailMock } as unknown as Client
  await expect(commitDetail(client, ID)).rejects.toThrow(FAILURE)

  expect(knownCommitDetail(client, ID)).toBeUndefined()
  await commitDetail(client, ID).catch(() => undefined)
  expect(commitDetailMock).toHaveBeenCalledTimes(2)
})
