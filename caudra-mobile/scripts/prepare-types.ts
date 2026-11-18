import { writeWebTheme } from "../web-theme.js"

// CI typechecks before Expo or Metro has generated the app's local declarations.
writeWebTheme()
await Bun.write("expo-env.d.ts", '/// <reference types="expo/types" />\n\n// NOTE: This file should not be edited and should be in your git ignore')
