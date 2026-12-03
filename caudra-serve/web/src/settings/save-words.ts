export const SAVE = "Save"
export const DISCARD = "Discard"
export const RELOAD = "Reload"
export const unsaved = (count: number) => `${count} unsaved ${count === 1 ? "change" : "changes"}`
