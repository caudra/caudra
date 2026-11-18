const { AndroidConfig, withAndroidManifest } = require("expo/config-plugins")

const SHARE_ACTIONS = ["android.intent.action.SEND", "android.intent.action.SEND_MULTIPLE"]
/** What the composer attaches: text and images, PDFs, and JSON, which it reads as text. */
const SHARE_TYPES = ["text/*", "image/*", "application/pdf", "application/json"]
const DEFAULT_CATEGORY = "android.intent.category.DEFAULT"

function shareFilter(action) {
  return {
    action: [{ $: { "android:name": action } }],
    category: [{ $: { "android:name": DEFAULT_CATEGORY } }],
    data: SHARE_TYPES.map((type) => ({ $: { "android:mimeType": type } })),
  }
}

/** Adds share intent filters to the main activity, replacing any it added before. */
function addShareFilters(manifest) {
  const activity = AndroidConfig.Manifest.getMainActivityOrThrow(manifest)
  const sharing = (filter) => filter.action?.some((action) => SHARE_ACTIONS.includes(action.$["android:name"]))
  activity["intent-filter"] = [...(activity["intent-filter"] ?? []).filter((filter) => !sharing(filter)), ...SHARE_ACTIONS.map(shareFilter)]
  return manifest
}

module.exports = function withShareIntents(config) {
  return withAndroidManifest(config, (config) => {
    config.modResults = addShareFilters(config.modResults)
    return config
  })
}
module.exports.addShareFilters = addShareFilters
