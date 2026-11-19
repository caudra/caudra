import { Pressable, Text, View } from "react-native"
import { checkDraft, checksLabel, failedCheck, NOTES, type Review } from "@/receipt/review"

export function ForgeReview({ review, draft }: { review: Review; draft: (text: string) => void }) {
  const pr = review.request
  return <View className="gap-1">
    {pr && <>
      <Text className="font-medium text-foreground">#{pr.number} {pr.title}</Text>
      <Text selectable className="text-muted-foreground">{pr.url}</Text>
      <Text selectable className="text-muted-foreground">{pr.state} · Review: {pr.review_decision?.replaceAll("_", " ") ?? NOTES.unknown}</Text>
      <Text selectable className="text-muted-foreground">PR head: {pr.head_sha}</Text>
    </>}
    {review.note && <Text className="text-muted-foreground">{review.note}</Text>}
    <Text accessibilityRole="header" className="text-foreground">{NOTES.checks}: {checksLabel(review)}</Text>
    {pr && review.checks?.map((check, index) => {
      const label = `${check.name}: ${(check.conclusion ?? (check.status === "completed" ? NOTES.unknown : check.status)).replaceAll("_", " ")}`
      return failedCheck(check) ? <Pressable key={index} accessibilityRole="button" accessibilityLabel={`${NOTES.fix} for ${check.name}`} onPress={() => draft(checkDraft(check, pr.head_sha))} className="min-h-11 justify-center">
        <Text className="text-destructive">{label} · {NOTES.fix}</Text>
      </Pressable> : <Text key={index} className="text-muted-foreground">{label}</Text>
    })}
  </View>
}
