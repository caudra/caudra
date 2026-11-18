import { Alert, Platform, ToastAndroid } from "react-native"

import { errorMessage } from "@/lib/error-message"
import type { Notifier } from "@/lib/notifier"

const ERROR_TITLE = "Error"
const UNDO = "Undo"
const DISMISS = "OK"

function brief(text: string) {
  if (Platform.OS === "android") ToastAndroid.show(text, ToastAndroid.SHORT)
  else Alert.alert(text)
}

/** What the store tells the user, as the platform's own toasts and alerts. */
export const nativeNotifier: Notifier = {
  message: brief,
  error: (text) => Alert.alert(ERROR_TITLE, text),
  undo: (text, undo) =>
    Alert.alert(text, undefined, [
      { text: UNDO, onPress: () => void undo().catch((error: unknown) => Alert.alert(ERROR_TITLE, errorMessage(error))) },
      { text: DISMISS, style: "cancel" },
    ]),
  update: () => {},
}
