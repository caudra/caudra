import { requireNativeViewManager, requireOptionalNativeModule, type PermissionResponse } from "expo-modules-core"
import type { NativeSyntheticEvent, ViewProps } from "react-native"

export type ScannerState = "starting" | "ready" | "paused" | "permission-denied" | "no-camera" | "error"

export interface QrScannerProps extends ViewProps {
  paused?: boolean
  onCode: (event: NativeSyntheticEvent<{ text: string }>) => void
  onState?: (event: NativeSyntheticEvent<{ state: ScannerState }>) => void
}

interface QrModule {
  hasCamera(): boolean
  getCameraPermission(): Promise<PermissionResponse>
  requestCameraPermission(): Promise<PermissionResponse>
}

export const qr = requireOptionalNativeModule<QrModule>("CaudraQr")
export const QrScannerView = qr ? requireNativeViewManager<QrScannerProps>("CaudraQr") : null
