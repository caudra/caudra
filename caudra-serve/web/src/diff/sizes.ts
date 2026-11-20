/** The diff's text size, which `diff.css` sets, and its line height. */
export const FONT_PX = 13
export const LINE_HEIGHT = 1.6
/** A hunk header's or fold's height in rem, which both draw and tell CodeMirror. */
export const SEPARATOR_REM = 2
/** The bar of stats and change navigation above a diff that is not compact. */
export const TOOLBAR_REM = 2.75

/** How tall a diff that is not compact draws with `rows` lines under one hunk header, as CSS. */
export const diffHeight = (rows: number) => `calc(${TOOLBAR_REM + SEPARATOR_REM}rem + ${rows * FONT_PX * LINE_HEIGHT}px)`
