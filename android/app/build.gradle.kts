// Configuración del módulo principal :app con AGP 9.5.3 (Kotlin integrado),
// Jetpack Compose, soporte de 32 y 64 bits (armeabi-v7a y arm64-v8a),
// firma Debug explícita y compilación obligatoria de Rust mediante script .sh.

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.compose.compiler)
    alias(libs.plugins.kotlin.serialization)
}

android {
    namespace = "com.novaportable.app"
    compileSdk {
        version = release(37) {
            minorApiLevel = 2
        }
    }
    ndkVersion = "28.2.13676358"

    defaultConfig {
        applicationId = "com.novaportable.app"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "1.0.0-debug"

        ndk {
            // Compilación explícita para arquitecturas ARM de 32 bits y 64 bits
            abiFilters += listOf("armeabi-v7a", "arm64-v8a")
        }
    }

    signingConfigs {
        getByName("debug") {
            storeFile = file("debug.keystore")
            storePassword = "android"
            keyAlias = "androiddebugkey"
            keyPassword = "android"
        }
    }

    buildTypes {
        debug {
            signingConfig = signingConfigs.getByName("debug")
            isDebuggable = true
        }
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.getByName("debug")
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    sourceSets {
        getByName("main") {
            jniLibs.directories.add("src/main/jniLibs")
        }
    }
}

val ensureDebugKeystore = tasks.register<Exec>("ensureDebugKeystore") {
    group = "signing"
    description = "Genera android/app/debug.keystore si no existe"
    workingDir = file("../..")
    commandLine("bash", "scripts/ensure-debug-keystore.sh", "android/app/debug.keystore")
}

// Tarea Gradle obligatoria que compila el crate Rust 1.100.1 para 32 y 64 bits usando scripts/build-rust.sh
val buildRustCore = tasks.register<Exec>("buildRustCore") {
    group = "rust"
    description = "Compila libnova_portable_core.so en Rust para armeabi-v7a y arm64-v8a"
    workingDir = file("../..")
    commandLine("bash", "scripts/build-rust.sh", "debug")
}

tasks.named("preBuild").configure {
    dependsOn(ensureDebugKeystore, buildRustCore)
}

dependencies {
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.lifecycle.runtime.ktx)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.navigation.compose)
    implementation(libs.androidx.documentfile)
    implementation(libs.kotlinx.coroutines.android)
    implementation(libs.kotlinx.serialization.json)

    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.compose.ui.graphics)
    implementation(libs.androidx.compose.ui.tooling.preview)
    implementation(libs.androidx.compose.material3)
    implementation(libs.androidx.compose.material.icons.extended)

    debugImplementation(libs.androidx.compose.ui.tooling)
}
