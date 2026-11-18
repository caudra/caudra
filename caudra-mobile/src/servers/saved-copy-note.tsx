import { Text, View } from "react-native"

/** What a screen showing the saved copy says about it. */
export function savedCopyText(savedAt: number): string {
  const when = new Date(savedAt).toLocaleString([], { dateStyle: "medium", timeStyle: "short" })
  return `Saved copy from ${when}. It updates when the server answers.`
}

/** Says the screen shows what the app saved of the server, not what it holds now. */
export function SavedCopyNote({ savedAt }: { savedAt: number }) {
  return (
    <View testID="saved-copy" className="border-b border-border bg-muted px-4 py-2">
      <Text className="text-sm text-muted-foreground">{savedCopyText(savedAt)}</Text>
    </View>
  )
}
