const path = require("node:path")

const appModules = path.resolve(__dirname, "node_modules")
/** Packages the web's modules share with the app, resolved from the app as Metro does, so both use one copy. */
const SHARED = ["react", "zod", "zustand", "@agentclientprotocol/sdk"]
/** Packages Babel compiles: jest-expo's own list, then the ES modules the app's and the web's code import. */
const TRANSFORMED = [
  "react-native",
  "@react-native",
  "@react-native-community",
  "expo",
  "@expo",
  "react-navigation",
  "@react-navigation",
  "standard-navigation",
  "@agentclientprotocol/sdk",
  "uniwind",
  "lucide-react-native",
  "mdast-util-",
  "micromark",
  "unist-util-",
  "decode-named-character-reference",
  "character-entities",
  "devlop",
  "ccount",
  "escape-string-regexp",
  "markdown-table",
  "longest-streak",
  "zwitch",
  "comark",
]
const SCRIPTS = "\\.[jt]sx?$"
/** Tests of the components in `src/dom/`, which run in the WebView. */
const DOM_TESTS = "<rootDir>/src/dom/"
const [babelJest, babelOptions] = require("jest-expo/jest-preset").transform[SCRIPTS]

/** What both projects share: Babel as jest-expo sets it up, and Metro's aliases. */
const shared = {
  modulePaths: [appModules],
  transform: { "\\.(?:mjs|[jt]sx?)$": [babelJest, { ...babelOptions, plugins: [path.join(__dirname, "jest.dynamic-import.js")] }] },
  transformIgnorePatterns: [
    `/node_modules/(?!(${TRANSFORMED.join("|")}))`,
    "/node_modules/react-native-reanimated/plugin/",
    "/node_modules/@react-native/babel-preset/",
  ],
  moduleNameMapper: {
    "^@/(.*)$": "<rootDir>/../caudra-serve/web/client/src/$1",
    "^#web/(.*)$": "<rootDir>/../caudra-serve/web/src/$1",
    "^~/(.*)$": "<rootDir>/src/$1",
    "^react-native-keyboard-controller$": "react-native-keyboard-controller/jest",
    ...Object.fromEntries(
      SHARED.flatMap((name) => [
        [`^${name}$`, path.join(appModules, name)],
        [`^${name}/(.*)$`, path.join(appModules, name, "$1")],
      ])
    ),
  },
}

module.exports = {
  projects: [
    {
      ...shared,
      displayName: "native",
      preset: "jest-expo",
      resolver: "react-native-reanimated/jest/resolver",
      setupFilesAfterEnv: ["<rootDir>/jest.setup.js"],
      testMatch: ["<rootDir>/src/**/*.test.tsx"],
      testPathIgnorePatterns: [DOM_TESTS],
    },
    // The WebView's components run in a browser, so their tests run in jsdom, without React Native's setup.
    {
      ...shared,
      displayName: "dom",
      testEnvironment: require.resolve("jest-environment-jsdom", { paths: [require.resolve("jest-expo")] }),
      testMatch: [`${DOM_TESTS}**/*.test.tsx`],
    },
  ],
}
