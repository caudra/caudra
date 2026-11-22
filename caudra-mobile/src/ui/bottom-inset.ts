import { useSafeAreaInsets } from "react-native-safe-area-context"

const END_GAP_PX = 16

/** Bottom padding for a screen's scroll content, clear of the home indicator or navigation bar. */
export function useBottomInset() {
  return { paddingBottom: useSafeAreaInsets().bottom + END_GAP_PX }
}
