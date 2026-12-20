plugins {
    alias(libs.plugins.android)
    alias(libs.plugins.compose)
}

val googlePush = providers.environmentVariable("MOBILE_GOOGLE_PUSH").orElse("1").get() == "1"
val pushSources = file("../../caudra-mobile/modules/push/android/src")
val pushCore = tasks.register<Sync>("pushCore") {
    from(pushSources.resolve("main/java")) {
        include("ai/caudra/push/*.kt")
        exclude("**/PushModule.kt")
    }
    into(layout.buildDirectory.dir("generated/push"))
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
        versionName = "0.1.$versionCode"
    }
    buildFeatures { compose = true }
    packaging { resources { merges += "META-INF/LICENSE.txt" } }
    sourceSets.named("main") {
        jniLibs.directories.add("../terminal-core/generated/jniLibs")
        resources.directories.add("../terminal-core/generated/resources")
        kotlin.directories.add("../terminal-core/generated/kotlin")
        kotlin.directories.add("build/generated/push")
    }
    sourceSets.named("test") {
        resources.directories.add("../terminal-core/generated/host")
        kotlin.directories.add(pushSources.resolve("test/java").path)
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildTypes {
        debug { applicationIdSuffix = ".debug" }
        create("dev") {
            initWith(getByName("release"))
            matchingFallbacks += "release"
            applicationIdSuffix = ".dev"
        }
    }
    if (googlePush) buildTypes.forEach { sourceSets.getByName(it.name).manifest.srcFile("src/embedded/AndroidManifest.xml") }
}

tasks.named("preBuild") { dependsOn(pushCore) }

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
