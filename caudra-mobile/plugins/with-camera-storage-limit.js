const { withAndroidManifest } = require("expo/config-plugins")

// expo-image-picker checks WRITE_EXTERNAL_STORAGE before opening the camera on API 28 and earlier.
module.exports = (config) => withAndroidManifest(config, (config) => {
  const manifest = config.modResults.manifest
  const name = "android.permission.WRITE_EXTERNAL_STORAGE"
  manifest["uses-permission"] = [
    ...(manifest["uses-permission"] ?? []).filter((permission) => permission.$["android:name"] !== name),
    { $: { "android:name": name, "android:maxSdkVersion": "28", "tools:node": "replace" } },
  ]
  return config
})
