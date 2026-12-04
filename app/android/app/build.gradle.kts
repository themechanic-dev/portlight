import java.util.Properties

plugins {
    id("com.android.application")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    id("dev.flutter.flutter-gradle-plugin")
}

// Our own release key (M10, 20/11/2026), outside the repository. toolchains/env.sh points HOME into the
// toolchains folder, so the real home comes from PL_REAL_HOME. Without the key a release is refused (ΓΝΩΣΤΑ-BUG
// 27/11/2026: signed with the debug key, it would not go in over the installed app), unless a test build asks for
// the debug key on purpose: PL_DEBUG_SIGNED=1.
val keyFile = File(System.getenv("PL_REAL_HOME") ?: System.getProperty("user.home"), ".android-keys/portlight-keystore.properties")
val debugSigned = System.getenv("PL_DEBUG_SIGNED") == "1"
val key = Properties().apply {
    if (keyFile.exists()) keyFile.inputStream().use { load(it) }
}

android {
    namespace = "store.themechanic.portlight"
    compileSdk = 36
    ndkVersion = "28.2.13676358"

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    defaultConfig {
        applicationId = "store.themechanic.portlight"
        // Android 9 and later: the oldest tested, on a real phone (his choice, 29/11/2026: «Ελάχιστο Android 9»).
        minSdk = 28
        targetSdk = 36
        versionCode = flutter.versionCode
        versionName = flutter.versionName
        // The core (Rust) and Tailscale (Go) are built for 64-bit ARM, as phones of the last years are.
        ndk { abiFilters += listOf("arm64-v8a") }
    }

    signingConfigs {
        create("release") {
            if (key.getProperty("storeFile") != null) {
                storeFile = File(key.getProperty("storeFile"))
                storePassword = key.getProperty("storePassword")
                keyAlias = key.getProperty("keyAlias")
                keyPassword = key.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        release {
            signingConfig = if (keyFile.exists()) signingConfigs.getByName("release") else signingConfigs.getByName("debug")
        }
    }

    packaging {
        // The libraries stay compressed in the APK (phase 0, test 8: 17.7 MB instead of 42 MB to download).
        jniLibs { useLegacyPackaging = true }
    }

    androidResources {
        localeFilters += listOf("en")
    }
}

// A release packed without our key stops here (debug builds and PL_DEBUG_SIGNED=1 test builds go on).
tasks.matching { it.name == "packageRelease" }.configureEach {
    doFirst {
        if (!keyFile.exists() && !debugSigned) {
            throw GradleException("No release key: ${keyFile.path} is missing. A release signed with the debug key " +
                "would not install over Portlight. For a test build only: PL_DEBUG_SIGNED=1.")
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

dependencies {
    // The Tailscale sign-in page in a Custom Tab: the app stays in front (phase 0, test 1).
    implementation("androidx.browser:browser:1.8.0")
}

flutter {
    source = "../.."
}
