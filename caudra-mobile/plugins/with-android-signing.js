const { withAppBuildGradle } = require("expo/config-plugins")

const START = "// caudra-release-signing:start"
const END = "// caudra-release-signing:end"
const SIGNING = `${START}
def caudraKeys = new Properties()
def caudraKeysFile = rootProject.file('../keystore.properties')
if (caudraKeysFile.isFile()) {
    caudraKeysFile.withInputStream { caudraKeys.load(it) }
}
def caudraKey = { name, env -> System.getenv(env) ?: caudraKeys.getProperty(name) }
def caudraStore = caudraKey('storeFile', 'CAUDRA_ANDROID_KEYSTORE')
def caudraStorePassword = caudraKey('storePassword', 'CAUDRA_ANDROID_PASSWORD')
def caudraAlias = caudraKey('keyAlias', 'CAUDRA_ANDROID_ALIAS')
def caudraKeyPassword = caudraKey('keyPassword', 'CAUDRA_ANDROID_KEY_PASSWORD')
def caudraStoreFile = caudraStore ? new File(caudraStore) : null
if (caudraStoreFile != null && !caudraStoreFile.isAbsolute()) {
    caudraStoreFile = rootProject.file('../' + caudraStore)
}
android {
    signingConfigs {
        release {
            storeFile caudraStoreFile
            storePassword caudraStorePassword
            keyAlias caudraAlias
            keyPassword caudraKeyPassword
        }
    }
    buildTypes.release.signingConfig = signingConfigs.release
}
gradle.taskGraph.whenReady { graph ->
    if (graph.allTasks.any { it.project == project && it.name.toLowerCase().contains('release') }) {
        if (!caudraStoreFile?.isFile() || !caudraStorePassword || !caudraAlias || !caudraKeyPassword) {
            throw new GradleException('Android release signing key is missing. Configure caudra-mobile/keystore.properties or CAUDRA_ANDROID_* variables; see keystore.properties.example. Debug builds do not need this key.')
        }
    }
}
${END}`

function applySigning(contents) {
  const start = contents.indexOf(START)
  if (start !== -1) {
    const end = contents.indexOf(END, start)
    if (end === -1) throw new Error("Incomplete Caudra signing block in app/build.gradle")
    return contents.slice(0, start) + SIGNING + contents.slice(end + END.length)
  }
  return `${contents.trimEnd()}\n\n${SIGNING}\n`
}

module.exports = function withAndroidSigning(config) {
  return withAppBuildGradle(config, (config) => {
    if (config.modResults.language !== "groovy") throw new Error("Caudra signing requires a Groovy app/build.gradle")
    config.modResults.contents = applySigning(config.modResults.contents)
    return config
  })
}
module.exports.applySigning = applySigning
