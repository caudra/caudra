import { expect, jest, test } from "@jest/globals"
import { act, render, screen } from "@testing-library/react-native"
import { PermissionStatus, type PermissionResponse } from "expo-modules-core"
import { AppState, type AppStateStatus } from "react-native"

import { ScanPairingCode } from "~/qr/scan-pairing-code"
import { qr } from "../../modules/qr"

const DENIED: PermissionResponse = { granted: false, canAskAgain: true, status: PermissionStatus.DENIED, expires: "never" }
const DENIED_TEXT = "Camera access is off. Allow it to scan, or paste the sign-in link instead."
const ALLOW_CAMERA = "Allow camera"

jest.mock("../../modules/qr", () => ({
  qr: {
    hasCamera: () => true,
    getCameraPermission: jest.fn(async () => ({ granted: false, canAskAgain: true, status: "denied", expires: "never" })),
    requestCameraPermission: jest.fn(async () => ({ granted: false, canAskAgain: true, status: "denied", expires: "never" })),
  },
  QrScannerView: null,
}))

test("denying the camera explains it once, without asking again when the dialog hands the app back", async () => {
  const native = jest.mocked(qr!)
  native.getCameraPermission.mockResolvedValue(DENIED)
  native.requestCameraPermission.mockResolvedValue(DENIED)
  const listeners: ((state: AppStateStatus) => void)[] = []
  Object.defineProperty(AppState, "currentState", { value: "active", configurable: true })
  jest.spyOn(AppState, "addEventListener").mockImplementation((_type, listener) => {
    listeners.push(listener)
    return { remove: () => undefined }
  })

  await render(<ScanPairingCode onLink={() => undefined} />)
  await act(async () => {
    for (const listener of listeners) listener("background")
  })
  await act(async () => {
    for (const listener of listeners) listener("active")
  })

  expect(native.requestCameraPermission).toHaveBeenCalledTimes(1)
  expect(screen.getByText(DENIED_TEXT)).toBeOnTheScreen()
  expect(screen.getByText(ALLOW_CAMERA)).toBeOnTheScreen()
})
