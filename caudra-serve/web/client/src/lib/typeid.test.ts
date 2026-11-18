import { describe, expect, test } from "bun:test"

import { currentSessionId, legacyIdBytes, messageCreatedAt, MESSAGE_PREFIX, newPrefixedId, typeIdBody, uuidV7 } from "@/lib/typeid"
import { MESSAGE_ID } from "@/test/ids"

const DRAWS = 1000
const LEGACY_SESSION = "4Qm8Mfo2VLLqDxkCzGtGv3"
const SESSION = "ses_0vkjvr2phecyyz4a0pmkzqbyq8"
const SUBAGENT = "tsk_review"
const LEGACY_SUBAGENT = "review"
const FOREIGN_CHILD = "toolu_01Review"
/** Past any clock this test runs at, so no id made before it holds the millisecond back. */
const EPOCH_MS = 4_000_000_000_000

test("message creation time decodes UUIDv7 and rejects unknown formats", () => {
  const uuid = "01890a5d-ac96-774b-bcce-b302099a8057"
  expect(messageCreatedAt(`msg_${typeIdBody(uuidBytes(uuid))}`)).toBe(0x01890a5dac96)
  for (const id of ["m1", "msg_7zzzzzzzzzzzzzzzzzzzzzzzzz", "msg_00000000000000000000000000", "msg_8zzzzzzzzzzzzzzzzzzzzzzzzz", "msg_01h455vb4pex5vsknk084sn02i"]) expect(messageCreatedAt(id)).toBeNull()
})

function uuidBytes(uuid: string): Uint8Array {
  return Uint8Array.from(uuid.replaceAll("-", "").match(/../g)!, (pair) => parseInt(pair, 16))
}

function uuidOf(bytes: Uint8Array): string {
  const hex = [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join("")
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`
}

describe("typeIdBody", () => {
  test.each([
    ["00000000-0000-0000-0000-000000000000", "00000000000000000000000000"],
    ["00000000-0000-0000-0000-000000000001", "00000000000000000000000001"],
    ["00000000-0000-0000-0000-00000000000a", "0000000000000000000000000a"],
    ["00000000-0000-0000-0000-000000000010", "0000000000000000000000000g"],
    ["00000000-0000-0000-0000-000000000020", "00000000000000000000000010"],
    ["ffffffff-ffff-ffff-ffff-ffffffffffff", "7zzzzzzzzzzzzzzzzzzzzzzzzz"],
    ["01890a5d-ac96-774b-bcce-b302099a8057", "01h455vb4pex5vsknk084sn02q"],
  ])("encodes %s as the TypeID spec does", (uuid, body) => {
    expect(typeIdBody(uuidBytes(uuid))).toBe(body)
  })
})

describe("uuidV7", () => {
  test("is a version 7 UUID of the RFC 4122 variant that holds the millisecond", () => {
    const uuid = uuidOf(uuidV7(EPOCH_MS))

    expect(uuid).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/)
    expect(parseInt(uuid.replaceAll("-", "").slice(0, 12), 16)).toBe(EPOCH_MS)
  })

  test("counts on from the last id in the same millisecond, whatever the random bytes", () => {
    const later = EPOCH_MS + 1
    const high = typeIdBody(uuidV7(later, new Uint8Array(16).fill(0xff)))
    const low = typeIdBody(uuidV7(later, new Uint8Array(16)))

    expect(low > high).toBe(true)
  })
})

test("message ids sort in the order they were made", () => {
  const ids = Array.from({ length: DRAWS }, () => newPrefixedId(MESSAGE_PREFIX))

  expect(ids.every((id) => MESSAGE_ID.test(id))).toBe(true)
  expect(new Set(ids).size).toBe(DRAWS)
  expect(ids.toSorted()).toEqual(ids)
})

describe("legacyIdBytes", () => {
  test.each([
    ["1111111111111111", new Uint8Array(16)],
    ["YcVfxkQb6JRzqk5kF2tNLv", new Uint8Array(16).fill(255)],
  ])("decodes %s to its sixteen bytes", (legacy, bytes) => {
    expect(legacyIdBytes(legacy)).toEqual(bytes)
  })

  test.each(["", "home", "111111111111111", "zzzzzzzzzzzzzzzzzzzzzz", "4Qm8Mfo2VLLqDxkCzGtGv0", SESSION])("refuses %p", (id) => {
    expect(legacyIdBytes(id)).toBeNull()
  })
})

describe("currentSessionId", () => {
  test.each([
    [LEGACY_SESSION, SESSION],
    [`${LEGACY_SESSION}/${SUBAGENT}`, `${SESSION}/${SUBAGENT}`],
    [SESSION, SESSION],
    [`${SESSION}/${SUBAGENT}`, `${SESSION}/${SUBAGENT}`],
    [`${SESSION}/${LEGACY_SUBAGENT}`, `${SESSION}/${SUBAGENT}`],
    [`${LEGACY_SESSION}/${LEGACY_SUBAGENT}`, `${SESSION}/${SUBAGENT}`],
    [`${SESSION}/${FOREIGN_CHILD}`, `${SESSION}/${FOREIGN_CHILD}`],
    ["home", "home"],
  ])("spells %s as %s", (id, current) => {
    expect(currentSessionId(id)).toBe(current)
  })
})
