import { requireNativeViewManager, requireOptionalNativeModule } from "expo-modules-core"
import type { Ref } from "react"
import type { NativeSyntheticEvent, ViewProps } from "react-native"

export type AppFrameHandle = { send: (text: string) => Promise<void>; revoke: () => Promise<void> }

interface FrameProps extends ViewProps {
  ref: Ref<AppFrameHandle>
  ticket: string
  onFrameMessage: (event: NativeSyntheticEvent<{ text: string }>) => void
}

const NAME = "CaudraAppFrame"
export const NativeAppFrame = requireOptionalNativeModule(NAME) ? requireNativeViewManager<FrameProps>(NAME) : null
