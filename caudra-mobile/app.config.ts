import type { ExpoConfig } from "expo/config"

type AppVariant = "debug" | "dev" | "prod"

type ApnsEnvironment = "development" | "production"

const VARIANTS: Record<AppVariant, { name: string; scheme: string; id: string; apnsEnvironment: ApnsEnvironment }> = {
  debug: { name: "Caudra debug", scheme: "caudra-debug", id: "ai.caudra.app.debug", apnsEnvironment: "development" },
  dev: { name: "Caudra dev", scheme: "caudra-dev", id: "ai.caudra.app.dev", apnsEnvironment: "production" },
  prod: { name: "Caudra", scheme: "caudra", id: "ai.caudra.app", apnsEnvironment: "production" },
}

function variant(): AppVariant {
  const value = process.env.APP_VARIANT ?? "debug"
  if (value in VARIANTS) return value as AppVariant
  throw new Error(`APP_VARIANT must be one of ${Object.keys(VARIANTS).join(", ")}, not "${value}"`)
}

export default (): ExpoConfig => {
  const current = variant()
  const { name, scheme, id, apnsEnvironment } = VARIANTS[current]
  return {
    name,
    slug: "caudra",
    scheme,
    version: "0.1.0",
    orientation: "default",
    icon: "./assets/icon.png",
    userInterfaceStyle: "automatic",
    ios: { bundleIdentifier: id, supportsTablet: true },
    android: {
      package: id,
      adaptiveIcon: {
        backgroundColor: "#14151a",
        foregroundImage: "./assets/android-icon-foreground.png",
        monochromeImage: "./assets/android-icon-monochrome.png",
      },
      permissions: ["android.permission.POST_NOTIFICATIONS"],
      blockedPermissions: ["android.permission.READ_EXTERNAL_STORAGE", "android.permission.SYSTEM_ALERT_WINDOW", "android.permission.VIBRATE"],
      predictiveBackGestureEnabled: true,
    },
    plugins: [
      "expo-router",
      ["expo-image-picker", { microphonePermission: false, cameraPermission: "Allow Caudra to take a photo to attach to your message." }],
      ["expo-secure-store", { configureAndroidBackup: false }],
      "./plugins/with-push-backup",
      "./plugins/with-notification-icon",
      "./plugins/with-camera-storage-limit",
      "./plugins/with-share-intents",
      "./plugins/with-android-signing",
      ["./plugins/with-ios-push", { apsEnvironment: apnsEnvironment }],
      ["expo-build-properties", { android: { usesCleartextTraffic: true } }],
    ],
    experiments: { typedRoutes: true, tsconfigPaths: false },
    extra: { appVariant: current, apnsEnvironment, build: process.env.CAUDRA_MOBILE_BUILD ?? null },
  }
}
