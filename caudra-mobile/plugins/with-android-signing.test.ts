import { expect, test } from "bun:test"
import { applySigning } from "./with-android-signing"

test("prebuild replaces its signing block without changing the debug configuration", () => {
  const template = "android { signingConfigs { debug { keyAlias 'androiddebugkey' } } }\n"
  const once = applySigning(template)
  expect(applySigning(once)).toBe(once)
  expect(once.startsWith(template)).toBe(true)
  expect(once).toContain("buildTypes.release.signingConfig = signingConfigs.release")
})

test("an incomplete generated block is not silently duplicated", () => {
  expect(() => applySigning("// caudra-release-signing:start\n")).toThrow("Incomplete Caudra signing block")
})
