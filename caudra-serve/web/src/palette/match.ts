export function matchesAction(action: { label: string; aliases?: string }, query: string) {
  const text = `${action.label} ${action.aliases ?? ""}`.toLowerCase()
  return query.toLowerCase().trim().split(/\s+/).every((word) => text.includes(word))
}
