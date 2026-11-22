import { Notice, SCREEN_NOTICE } from "~/ui/notice"

/** What a screen showing the saved copy says about it. */
export function savedCopyText(savedAt: number): string {
  const when = new Date(savedAt).toLocaleString([], { dateStyle: "medium", timeStyle: "short" })
  return `Saved copy from ${when}. It updates when the server answers.`
}

/** Says the screen shows what the app saved of the server, not what it holds now. */
export function SavedCopyNote({ savedAt }: { savedAt: number }) {
  return <Notice testID="saved-copy" className={SCREEN_NOTICE} text={savedCopyText(savedAt)} />
}
