const { withGradleProperties } = require("expo/config-plugins")

const PROPERTY = "caudra.googlePush"

/** Sets the Gradle property that decides whether the push module bundles UnifiedPush's embedded FCM distributor. */
function applyGooglePush(properties, enabled) {
  const value = String(enabled)
  const kept = properties.filter((item) => item.type !== "property" || item.key !== PROPERTY)
  return [...kept, { type: "property", key: PROPERTY, value }]
}

module.exports = function withGooglePush(config, { enabled }) {
  if (typeof enabled !== "boolean") throw new Error("with-google-push needs { enabled: boolean }")
  return withGradleProperties(config, (config) => {
    config.modResults = applyGooglePush(config.modResults, enabled)
    return config
  })
}
module.exports.applyGooglePush = applyGooglePush
module.exports.PROPERTY = PROPERTY
