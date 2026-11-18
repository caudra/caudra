const { IOSConfig, withDangerousMod, withEntitlementsPlist, withInfoPlist, withXcodeProject } = require("expo/config-plugins")
const { copyFile, mkdir, writeFile } = require("node:fs/promises")
const { basename, join } = require("node:path")

const TARGET = "CaudraNotifications"
const EXTENSION_ID_SUFFIX = ".notifications"
const KEYCHAIN_GROUP_SUFFIX = ".push"
/** Info.plist key both targets read the shared keychain access group from, with the team prefix filled in by Xcode. */
const KEYCHAIN_GROUP_KEY = "CaudraKeychainGroup"
const TEAM_PREFIX = "$(AppIdentifierPrefix)"
const INFO_PLIST = "Info.plist"
const ENTITLEMENTS = `${TARGET}.entitlements`
const SOURCES = [
  join(__dirname, "../modules/push/ios-extension/NotificationService.swift"),
  join(__dirname, "../modules/push/ios-extension/WebPush.swift"),
  join(__dirname, "../modules/push/ios/PushKeys.swift"),
]
const SERVICE_EXTENSION_POINT = "com.apple.usernotifications.service"
const PRINCIPAL_CLASS = "$(PRODUCT_MODULE_NAME).NotificationService"
const LOCAL_NETWORK_USAGE = "Caudra connects to your server directly when both are on the same network."
const DEFAULT_BUILD_NUMBER = "1"
const SWIFT_VERSION = "5.0"
const RESOURCES_PHASE = "Resources"
/** The phase xcode's addTarget gives the app to embed an app extension. */
const EMBED_PHASE = "Copy Files"
const COPIED_SETTINGS = ["IPHONEOS_DEPLOYMENT_TARGET", "DEVELOPMENT_TEAM", "TARGETED_DEVICE_FAMILY"]

function escapeXml(value) {
  return value.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
}

function plistValue(value, indent) {
  const pad = "\t".repeat(indent)
  if (typeof value === "string") return `${pad}<string>${escapeXml(value)}</string>`
  if (Array.isArray(value)) return `${pad}<array>\n${value.map((item) => plistValue(item, indent + 1)).join("\n")}\n${pad}</array>`
  const entries = Object.entries(value).map(([key, item]) => `${pad}\t<key>${escapeXml(key)}</key>\n${plistValue(item, indent + 1)}`)
  return `${pad}<dict>\n${entries.join("\n")}\n${pad}</dict>`
}

function plist(value) {
  return `<?xml version="1.0" encoding="UTF-8"?>\n<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n<plist version="1.0">\n${plistValue(value, 0)}\n</plist>\n`
}

function keychainGroup(appId) {
  return `${TEAM_PREFIX}${appId}${KEYCHAIN_GROUP_SUFFIX}`
}

function extensionInfo(config) {
  return {
    CFBundleDevelopmentRegion: "$(DEVELOPMENT_LANGUAGE)",
    CFBundleDisplayName: TARGET,
    CFBundleExecutable: "$(EXECUTABLE_NAME)",
    CFBundleIdentifier: "$(PRODUCT_BUNDLE_IDENTIFIER)",
    CFBundleInfoDictionaryVersion: "6.0",
    CFBundleName: "$(PRODUCT_NAME)",
    CFBundlePackageType: "$(PRODUCT_BUNDLE_PACKAGE_TYPE)",
    CFBundleShortVersionString: config.version,
    CFBundleVersion: config.ios?.buildNumber ?? DEFAULT_BUILD_NUMBER,
    [KEYCHAIN_GROUP_KEY]: keychainGroup(config.ios.bundleIdentifier),
    NSExtension: { NSExtensionPointIdentifier: SERVICE_EXTENSION_POINT, NSExtensionPrincipalClass: PRINCIPAL_CLASS },
  }
}

function withAppEntitlements(config, apsEnvironment) {
  return withEntitlementsPlist(config, (config) => {
    const appId = config.ios.bundleIdentifier
    const groups = config.modResults["keychain-access-groups"] ?? []
    config.modResults["aps-environment"] = apsEnvironment
    // The app's own group stays first: it is where items saved without a group, such as SecureStore's, go.
    config.modResults["keychain-access-groups"] = [...new Set([`${TEAM_PREFIX}${appId}`, ...groups, keychainGroup(appId)])]
    return config
  })
}

function withAppInfo(config) {
  return withInfoPlist(config, (config) => {
    config.modResults[KEYCHAIN_GROUP_KEY] = keychainGroup(config.ios.bundleIdentifier)
    config.modResults.NSAppTransportSecurity = { ...config.modResults.NSAppTransportSecurity, NSAllowsLocalNetworking: true }
    config.modResults.NSLocalNetworkUsageDescription = LOCAL_NETWORK_USAGE
    return config
  })
}

function withExtensionFiles(config) {
  return withDangerousMod(config, ["ios", async (config) => {
    const directory = join(config.modRequest.platformProjectRoot, TARGET)
    await mkdir(directory, { recursive: true })
    await Promise.all([
      ...SOURCES.map((source) => copyFile(source, join(directory, basename(source)))),
      writeFile(join(directory, INFO_PLIST), plist(extensionInfo(config))),
      writeFile(join(directory, ENTITLEMENTS), plist({ "keychain-access-groups": [keychainGroup(config.ios.bundleIdentifier)] })),
    ])
    return config
  }])
}

/** Moves the extension's copy phase next to Resources: after the script phases, Xcode reports a dependency cycle. */
function embedBeforeScripts(appTarget) {
  const phases = appTarget.buildPhases
  const [embed] = phases.splice(phases.findLastIndex((phase) => phase.comment === EMBED_PHASE), 1)
  phases.splice(phases.findIndex((phase) => phase.comment === RESOURCES_PHASE) + 1, 0, embed)
}

function withExtensionTarget(config) {
  return withXcodeProject(config, (config) => {
    const project = config.modResults
    if (project.pbxTargetByName(TARGET)) return config
    const appTarget = project.getFirstTarget()
    const appSettings = IOSConfig.XcodeUtils.getBuildConfigurationsForListId(project, appTarget.firstTarget.buildConfigurationList)
      .map(([, configuration]) => configuration.buildSettings)
      .find((settings) => settings.PRODUCT_BUNDLE_IDENTIFIER) ?? {}

    // addTarget writes the app's dependency on the extension into these sections, which the template lacks.
    const objects = project.hash.project.objects
    objects.PBXTargetDependency ??= {}
    objects.PBXContainerItemProxy ??= {}

    const sources = SOURCES.map((source) => basename(source))
    const group = project.addPbxGroup(sources, TARGET, TARGET)
    project.addToPbxGroup(group.uuid, project.getFirstProject().firstProject.mainGroup)
    for (const file of [INFO_PLIST, ENTITLEMENTS]) project.addFile(file, group.uuid)

    // Also embeds the extension into the app, through a copy phase it appends to the app target.
    const target = project.addTarget(TARGET, "app_extension", TARGET, `${config.ios.bundleIdentifier}${EXTENSION_ID_SUFFIX}`)
    project.addBuildPhase(sources, "PBXSourcesBuildPhase", "Sources", target.uuid)
    project.addBuildPhase([], "PBXResourcesBuildPhase", RESOURCES_PHASE, target.uuid)
    project.addBuildPhase([], "PBXFrameworksBuildPhase", "Frameworks", target.uuid)
    embedBeforeScripts(appTarget.firstTarget)

    const copied = Object.fromEntries(COPIED_SETTINGS.filter((key) => appSettings[key] !== undefined).map((key) => [key, appSettings[key]]))
    for (const [, configuration] of IOSConfig.XcodeUtils.getBuildConfigurationsForListId(project, target.pbxNativeTarget.buildConfigurationList)) {
      Object.assign(configuration.buildSettings, copied, {
        INFOPLIST_FILE: `${TARGET}/${INFO_PLIST}`,
        CODE_SIGN_ENTITLEMENTS: `${TARGET}/${ENTITLEMENTS}`,
        CODE_SIGN_STYLE: "Automatic",
        GENERATE_INFOPLIST_FILE: "NO",
        SWIFT_VERSION,
        CLANG_ENABLE_MODULES: "YES",
      })
    }
    return config
  })
}

/** iOS push: the Notification Service Extension that decrypts Web Push, its keychain sharing, and APNs entitlements. */
module.exports = function withIosPush(config, { apsEnvironment }) {
  config = withAppEntitlements(config, apsEnvironment)
  config = withAppInfo(config)
  config = withExtensionFiles(config)
  return withExtensionTarget(config)
}
