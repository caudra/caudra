const { AndroidConfig, withAndroidManifest, withDangerousMod } = require("expo/config-plugins")
const { mkdir, writeFile } = require("node:fs/promises")
const { join } = require("node:path")

const BACKUP = "caudra_backup_rules"
const EXTRACTION = "caudra_data_extraction_rules"
const EXCLUSIONS = [
  ["sharedpref", "SecureStore"],
  ["sharedpref", "SecureStore.xml"],
  ["sharedpref", "unifiedpush.connector.xml"],
  ["sharedpref", "ai.caudra.push.xml"],
  ["sharedpref", "ai.caudra.push.answers.v1.xml"],
  ["sharedpref", "ai.caudra.push.alerts.xml"],
  ["database", "unifiedpush-connector"],
  ["database", "unifiedpush-connector-journal"],
  ["file", "servers/"],
]
const EXCLUDE_XML = EXCLUSIONS.map(([domain, path]) => `    <exclude domain="${domain}" path="${path}" />`).join("\n")

module.exports = function withPushBackup(config) {
  config = withAndroidManifest(config, (config) => {
    const application = AndroidConfig.Manifest.getMainApplicationOrThrow(config.modResults)
    application.$["android:fullBackupContent"] = `@xml/${BACKUP}`
    application.$["android:dataExtractionRules"] = `@xml/${EXTRACTION}`
    return config
  })
  return withDangerousMod(config, ["android", async (config) => {
    const directory = join(config.modRequest.platformProjectRoot, "app/src/main/res/xml")
    await mkdir(directory, { recursive: true })
    await Promise.all([
      writeFile(join(directory, `${BACKUP}.xml`), `<full-backup-content>\n${EXCLUDE_XML}\n</full-backup-content>\n`),
      writeFile(join(directory, `${EXTRACTION}.xml`), `<data-extraction-rules>\n  <cloud-backup>\n${EXCLUDE_XML}\n  </cloud-backup>\n  <device-transfer>\n${EXCLUDE_XML}\n  </device-transfer>\n</data-extraction-rules>\n`),
    ])
    return config
  }])
}
