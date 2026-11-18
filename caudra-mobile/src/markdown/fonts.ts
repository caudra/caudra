import { Platform, type TextStyle } from "react-native"

/** The platform's monospace face, for code and command output. */
export const MONO: TextStyle = { fontFamily: Platform.select({ ios: "Menlo", default: "monospace" }) }
