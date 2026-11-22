/** What a shell reads as one word without quotes. */
const PLAIN_WORD = /^[\w@%+=:,./-]+$/

/** `path` as one word a POSIX shell reads back unchanged: as it is when it needs no quotes, else in single quotes. */
export function shellQuoted(path: string): string {
  return PLAIN_WORD.test(path) ? path : `'${path.replaceAll("'", `'\\''`)}'`
}
