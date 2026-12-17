jest.mock("react-native-gesture-handler", () => ({
  GestureHandlerRootView: require("react-native").View,
  GestureDetector: require("react-native").View,
  useManualGesture: () => ({}),
}))
require("react-native-reanimated").setUpTests()
// The native View mock supplies measure(), but not the synchronous layout API.
require("react-native").View.prototype.getBoundingClientRect = () => ({ top: 0, bottom: 0 })
jest.mock("expo-clipboard", () => ({ setStringAsync: jest.fn(async () => true) }))
jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)
// Jest does not run Metro's CSS transform. Supply the native switch's theme tokens.
for (const theme of ["light", "dark"]) {
  require("uniwind").Uniwind.updateCSSVariables(theme, { "--input": "#aaa", "--primary": "#111", "--muted-foreground": "#555", "--primary-foreground": "#fff" })
}
