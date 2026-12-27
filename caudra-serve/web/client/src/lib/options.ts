/** Choices of a list under one heading, or under none. */
export interface OptionGroup {
  label?: string
  options: { value: string; label: string; detail?: string }[]
}

/** `groups` with only the options whose label, value, or heading hold every word of `query`, and no empty group. */
export function matchingOptions(groups: readonly OptionGroup[], query: string): OptionGroup[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  return groups
    .map((group) => ({
      ...group,
      options: group.options.filter((option) => {
        const named = `${option.label} ${option.value} ${group.label ?? ""}`.toLowerCase()
        return words.every((word) => named.includes(word))
      }),
    }))
    .filter((group) => group.options.length > 0)
}
