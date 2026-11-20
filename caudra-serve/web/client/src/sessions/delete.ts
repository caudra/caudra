/** What a confirmation asks before deleting `count` sessions, the first named `label`. */
export function deleteTitle(count: number, label: string): string {
  return count === 1 ? `Delete “${label}”?` : `Delete ${count} sessions?`
}

export function deleteEffect(count: number): string {
  return count === 1
    ? "This deletes the session and its history, and unlinks it from board cards. You can't undo this. If it is working, it stops first."
    : "This deletes the sessions and their history, and unlinks them from board cards. You can't undo this. Any that are working stop first."
}
