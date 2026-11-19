import { setStringAsync } from "expo-clipboard"

import { nativeNotifier } from "~/servers/notifier"

export const COPY = "Copy"
export const COPIED = "Copied"
const COPY_FAILED = "Could not copy the text."

export async function copyText(text: string) {
  const written = await setStringAsync(text).catch(() => false)
  if (written) nativeNotifier.message(COPIED)
  else nativeNotifier.error(COPY_FAILED)
  return written
}
