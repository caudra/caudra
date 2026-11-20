require("react-native-reanimated").setUpTests()
jest.mock("expo-clipboard", () => ({ setStringAsync: jest.fn(async () => true) }))
