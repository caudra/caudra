import { Alert } from "react-native"

const CANCEL = "Cancel"

export function confirmAction(title: string, detail: string, action: string, onConfirm: () => void) {
  Alert.alert(title, detail, [
    { text: CANCEL, style: "cancel" },
    { text: action, style: "destructive", onPress: onConfirm },
  ])
}
