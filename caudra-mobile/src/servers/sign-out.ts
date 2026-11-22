import { confirmAction } from "~/ui/confirm-action"

export const SIGN_OUT = "Sign out"
const SIGN_OUT_DETAIL = "This phone forgets the server and needs a new sign-in link to reach it again."

export function confirmSignOut(name: string, signOut: () => Promise<void>) {
  confirmAction(`${SIGN_OUT} of ${name}?`, SIGN_OUT_DETAIL, SIGN_OUT, signOut)
}
