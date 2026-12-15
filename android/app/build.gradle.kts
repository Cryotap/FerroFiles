plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// The signing key comes from the environment, so it is never in the repository.
val keystore = System.getenv("ANDROID_KEYSTORE_FILE")?.takeIf { it.isNotEmpty() }

android {
    namespace = "io.ferrofiles.app"
    compileSdk = 36
    defaultConfig {
        applicationId = "io.ferrofiles.app"
        minSdk = 26
        targetSdk = 36
        // Google Play needs this to go up with every upload.
        versionCode = System.getenv("GITHUB_RUN_NUMBER")?.toIntOrNull() ?: 1
        versionName = "0.1.${versionCode}"
    }
    signingConfigs {
        if (keystore != null) create("release") {
            storeFile = file(keystore)
            storePassword = System.getenv("ANDROID_KEYSTORE_PASSWORD")
            keyAlias = System.getenv("ANDROID_KEY_ALIAS")
            keyPassword = System.getenv("ANDROID_KEY_PASSWORD")?.takeIf { it.isNotEmpty() } ?: storePassword
        }
    }
    buildTypes {
        release { signingConfig = signingConfigs.findByName("release") }
        // Sign the test build with the same key, so either one installs over the other.
        debug { signingConfigs.findByName("release")?.let { signingConfig = it } }
    }
    lint { checkReleaseBuilds = false }
    // The Rust program is shipped as libfz.so and must be unpacked so it can be run.
    packaging { jniLibs { useLegacyPackaging = true } }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
}
