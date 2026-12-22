import java.security.MessageDigest

plugins {
    alias(libs.plugins.android)
    alias(libs.plugins.compose)
}

val googlePush = providers.environmentVariable("MOBILE_GOOGLE_PUSH").orElse("1").get() == "1"

val web = file("../../caudra-serve/web")
val modules = web.resolve("node_modules")
val diagramFiles = mapOf(
    "pele/dist/pele.global.js" to "0b0a46c57a5a6971670c09f5ec4066705bd78505f90fd11adf6260325efa0910",
    "dompurify/dist/purify.min.js" to "cd37898f9782adf54820c413191b5691803f0f137c799d6edcfd38523b4c2c31",
    "pele/LICENSE" to "311bccc30de6f7b9cbfb64232bb0c911ccb2191abe316550813ae25b2c7925b9",
    "dompurify/LICENSE" to "cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30",
)
val theme = modules.resolve("material-icon-theme")
val webModules = tasks.register<Exec>("webModules") {
    workingDir(web)
    onlyIf { !theme.resolve("dist/material-icons.json").isFile || diagramFiles.keys.any { !modules.resolve(it).isFile } }
    commandLine("bun", "install", "--frozen-lockfile", "--ignore-scripts")
}
val diagramAssets = tasks.register<Sync>("diagramAssets") {
    dependsOn(webModules)
    inputs.property("files", diagramFiles)
    inputs.files(diagramFiles.keys.map { modules.resolve(it) })
    from(modules) {
        include(diagramFiles.keys)
        includeEmptyDirs = false
        eachFile {
            val hash = MessageDigest.getInstance("SHA-256").digest(file.readBytes()).toHexString()
            check(hash == diagramFiles.getValue(path)) { "Unexpected $path. Install the web client’s locked dependencies." }
        }
    }
    into(layout.buildDirectory.dir("generated/diagrams"))
}

val icons = file("../scripts/icons")
val iconModules = tasks.register<Exec>("iconModules") {
    workingDir(icons)
    inputs.files(icons.resolve("package.json"), icons.resolve("bun.lock"))
    outputs.dir(icons.resolve("node_modules"))
    commandLine("bun", "install", "--frozen-lockfile", "--ignore-scripts")
}
val iconAssets = tasks.register<Exec>("iconAssets") {
    dependsOn(webModules, iconModules)
    workingDir(icons)
    inputs.files(icons.resolve("generate.ts"), icons.resolve("bun.lock"), web.resolve("src/lib/file-icons.ts"), web.resolve("package.json"))
    inputs.dir(theme)
    val output = layout.buildDirectory.dir("generated/icons")
    outputs.dir(output)
    commandLine("bun", "generate.ts", output.get().asFile)
}

android {
    namespace = "ai.caudra.android"
    compileSdk = 37
    defaultConfig {
        applicationId = "ai.caudra.android"
        minSdk = 24
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        ndk.abiFilters += providers.gradleProperty("abis").orElse("arm64-v8a,x86_64").get().split(',')
        targetSdk = 37
        versionCode = providers.gradleProperty("buildNumber").orElse("1").get().toInt()
        versionName = providers.gradleProperty("shippingVersion").orElse("0.1.$versionCode").get()
    }
    buildFeatures { compose = true }
    packaging { resources { merges += "META-INF/LICENSE.txt" } }
    sourceSets.named("main") {
        assets.directories.add("build/generated/diagrams")
        assets.directories.add("build/generated/icons")
        providers.gradleProperty("releaseAssets").orNull?.let { assets.directories.add(it) }
        jniLibs.directories.add("../terminal-core/generated/jniLibs")
        resources.directories.add("../terminal-core/generated/resources")
        kotlin.directories.add("../terminal-core/generated/kotlin")
    }
    sourceSets.named("test") {
        resources.directories.add("../terminal-core/generated/host")
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildTypes {
        debug { applicationIdSuffix = ".debug" }
        create("preview") {
            initWith(getByName("release"))
            matchingFallbacks += "release"
            applicationIdSuffix = ".preview"
        }
        create("dev") {
            initWith(getByName("release"))
            matchingFallbacks += "release"
            applicationIdSuffix = ".dev"
        }
    }
    if (googlePush) buildTypes.forEach { sourceSets.getByName(it.name).manifest.srcFile("src/embedded/AndroidManifest.xml") }
}

tasks.named("preBuild") { dependsOn(diagramAssets, iconAssets) }

dependencies {
    implementation(libs.core)
    implementation(libs.splashscreen)
    implementation(libs.biometric)
    implementation(libs.fragment)
    implementation(libs.unifiedpush)
    if (googlePush) implementation(libs.embedded)
    implementation(platform(libs.bom))
    implementation(libs.material)
    implementation(libs.icons)
    implementation(libs.activity)
    implementation(libs.lifecycle)
    implementation(libs.viewmodel)
    implementation(libs.preview)
    debugImplementation(libs.tooling)
    debugImplementation(libs.composeTestManifest)
    androidTestImplementation(platform(libs.bom))
    androidTestImplementation(libs.composeTest)
    androidTestImplementation(libs.testRunner)
    androidTestImplementation(libs.espresso)
    implementation(libs.camera)
    implementation(libs.cameraLifecycle)
    implementation(libs.cameraView)
    implementation(libs.zxing)
    implementation(libs.commonmark)
    implementation(libs.commonmarkTables)
    implementation(libs.commonmarkStrikethrough)
    implementation(libs.commonmarkAutolink)
    implementation(libs.commonmarkTasks)
    implementation(libs.commonmarkFootnotes)
    implementation(libs.okhttp)
    implementation(libs.jna) { artifact { type = "aar" } }
    testImplementation(libs.jna)
    testImplementation(libs.junit)
    testImplementation(libs.json)
    testImplementation(libs.mockwebserver)
    testImplementation(libs.coroutinesTest)
}
