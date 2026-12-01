const { AndroidConfig, withAndroidManifest, withGradleProperties } = require("expo/config-plugins")

const PROPERTY = "caudra.googlePush"
const RECEIVE_PERMISSION = "com.google.android.c2dm.permission.RECEIVE"
const SEND_PERMISSION = "com.google.android.c2dm.permission.SEND"
const REGISTRATION = "com.google.android.c2dm.intent.REGISTRATION"
const RECEIVER = "ai.caudra.push.GoogleRegistrationReceiver"

/** Sets the Gradle property that decides whether the push module bundles UnifiedPush's embedded FCM distributor. */
function applyGooglePush(properties, enabled) {
  const value = String(enabled)
  const kept = properties.filter((item) => item.type !== "property" || item.key !== PROPERTY)
  return [...kept, { type: "property", key: PROPERTY, value }]
}

/**
 * Declares, only with Google push, the permission Play services delivers to and the receiver that hears it refuse a
 * registration, which the distributor only logs.
 */
function applyGoogleManifest(manifest, enabled) {
  const root = manifest.manifest
  const application = AndroidConfig.Manifest.getMainApplicationOrThrow(manifest)
  const permissions = (root["uses-permission"] ?? []).filter((item) => item.$["android:name"] !== RECEIVE_PERMISSION)
  const receivers = (application.receiver ?? []).filter((item) => item.$["android:name"] !== RECEIVER)
  root["uses-permission"] = enabled ? [...permissions, { $: { "android:name": RECEIVE_PERMISSION } }] : permissions
  application.receiver = enabled
    ? [...receivers, {
        $: { "android:name": RECEIVER, "android:exported": "true", "android:permission": SEND_PERMISSION },
        "intent-filter": [{ action: [{ $: { "android:name": REGISTRATION } }] }],
      }]
    : receivers
  return manifest
}

module.exports = function withGooglePush(config, { enabled }) {
  if (typeof enabled !== "boolean") throw new Error("with-google-push needs { enabled: boolean }")
  config = withGradleProperties(config, (config) => {
    config.modResults = applyGooglePush(config.modResults, enabled)
    return config
  })
  return withAndroidManifest(config, (config) => {
    config.modResults = applyGoogleManifest(config.modResults, enabled)
    return config
  })
}
module.exports.applyGooglePush = applyGooglePush
module.exports.applyGoogleManifest = applyGoogleManifest
module.exports.PROPERTY = PROPERTY
module.exports.RECEIVER = RECEIVER
