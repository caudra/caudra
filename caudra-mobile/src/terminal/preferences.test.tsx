import { expect, jest, test } from "@jest/globals"
import * as SecureStore from "expo-secure-store"

import { DEFAULT_PREFERENCES, PREFERENCES_KEY, terminalPreferences } from "~/terminal/preferences"

jest.mock("expo-secure-store", () => ({ getItem: jest.fn(() => JSON.stringify({ volumeKeys: true, retired: 1 })) }))

test("stored preferences read over the defaults, so one added since starts at its default", () => {
  expect(terminalPreferences().getState()).toEqual({ ...DEFAULT_PREFERENCES, volumeKeys: true })
  expect(SecureStore.getItem).toHaveBeenCalledWith(PREFERENCES_KEY)
})
