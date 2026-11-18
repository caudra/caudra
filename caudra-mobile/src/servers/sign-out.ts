import { Alert } from "react-native"

export const SIGN_OUT = "Sign out"
const CANCEL = "Cancel"
const SIGN_OUT_DETAIL = "This phone forgets the server and needs a new sign-in link to reach it again."

export function confirmSignOut(name: string, signOut: () => Promise<void>) {
  Alert.alert(`${SIGN_OUT} of ${name}?`, SIGN_OUT_DETAIL, [
    { text: CANCEL, style: "cancel" },
    { text: SIGN_OUT, style: "destructive", onPress: () => void signOut() },
  ])
}
