import { KeyboardAwareScrollView } from "react-native-keyboard-controller"
import { withUniwind } from "uniwind"

/** A scroll view that keeps the focused input above the keyboard. */
export const KeyboardScroll = withUniwind(KeyboardAwareScrollView)
