import { expect, test } from "bun:test"
import { featureNotice, MINIMUM_SERVER_VERSION, versionNotice } from "./compatibility"

test.each(["0.1.9", "0.2.0-preview.9", "0.2.0-preview.16+local"])("warns about old server %s", (version) => {
  expect(versionNotice(version)).toContain(MINIMUM_SERVER_VERSION)
})

test.each([MINIMUM_SERVER_VERSION, "0.2.0-preview.100", "0.2.0", "0.10.0-preview.1", undefined, "development"])("does not claim %s is too old", (version) => {
  expect(versionNotice(version)).toBeNull()
})

test("an advertised feature works independently of the version floor and unrelated flags", () => {
  expect(featureNotice(["diff"], "session/changes", "session changes")).toBe("This server is too old for session changes. Update Caudra on the computer.")
  expect(featureNotice(["session/changes"], "session/changes", "session changes")).toBeNull()
})
