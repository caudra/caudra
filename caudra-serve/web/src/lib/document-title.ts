export const APP_TITLE = "Caudra"
const SEPARATOR = " · "

export type TitlePart = string | null | undefined

/** The browser tab's title: how many sessions need the user, what the page
 * shows, where that lives, and last Caudra, each part named once. */
export function documentTitle(needing: number, parts: readonly TitlePart[] = []): string {
  const title = [...new Set([...parts.filter((part) => !!part), APP_TITLE])].join(SEPARATOR)
  return needing > 0 ? `(${needing}) ${title}` : title
}
