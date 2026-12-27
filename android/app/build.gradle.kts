import java.util.Properties
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// A properties file outside the repository with storeFile, storePassword, keyAlias and keyPassword.
val signingFile = providers.gradleProperty("stripes.signing")
    .orElse(providers.environmentVariable("STRIPES_SIGNING"))
    .orNull?.takeIf { it.isNotBlank() }

android {
    namespace = "app.stripes"
    compileSdk = 35
    buildToolsVersion = "35.0.0"
    ndkVersion = "28.2.13676358" // only to strip the Rust library

    defaultConfig {
        applicationId = "app.stripes"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
    }

    if (signingFile != null) {
        val path = file(signingFile)
        val values = Properties().apply { path.inputStream().use { load(it) } }
        signingConfigs.create("release") {
            // A relative path counts from the properties file.
            storeFile = path.parentFile.resolve(values.getProperty("storeFile"))
            storePassword = values.getProperty("storePassword")
            keyAlias = values.getProperty("keyAlias")
            keyPassword = values.getProperty("keyPassword")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfig = signingConfigs.findByName("release")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    packaging {
        // Not compressed: Android loads the library straight from the APK.
        jniLibs.useLegacyPackaging = false
        resources.excludes += listOf("META-INF/**", "kotlin/**", "**/*.kotlin_builtins", "DebugProbesKt.bin")
    }

    lint {
        // Those constructors are for layouts in XML, and there are none.
        disable += "ViewConstructor"
    }

    // No list of libraries, encrypted for Google, in the APK.
    dependenciesInfo {
        includeInApk = false
        includeInBundle = false
    }
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_17
    }
}

dependencies {
    implementation("com.google.zxing:core:3.5.3")
}
