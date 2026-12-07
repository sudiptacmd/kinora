import java.util.Properties

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.android)
    alias(libs.plugins.kotlin.compose)
}

val repoRoot = rootDir.parentFile
val abis = (findProperty("kinora.abis") as String).split(",").map { it.trim() }.filter { it.isNotEmpty() }
val versionNameProp = (findProperty("kinora.versionName") as String?) ?: "0.5.0-beta"
val versionCodeProp = ((findProperty("kinora.versionCode") as String?) ?: "500").toInt()

val localProps = Properties().apply {
    val f = rootDir.resolve("local.properties")
    if (f.exists()) f.inputStream().use { load(it) }
}
val sdkDir = localProps.getProperty("sdk.dir") ?: System.getenv("ANDROID_HOME") ?: ""
val ndkVersion = "29.0.14206865"
val jniLibsDir = layout.buildDirectory.dir("rustJniLibs")

// Release signing comes from the environment (CI) or ~/.kinora-signing/signing.properties; never from the repo.
val signing = Properties().apply {
    val f = File(System.getProperty("user.home"), ".kinora-signing/signing.properties")
    if (f.exists()) f.inputStream().use { load(it) }
}
fun signingValue(key: String, env: String): String? = System.getenv(env) ?: signing.getProperty(key)

android {
    namespace = "io.github.sudiptacmd.kinora"
    compileSdk = 35
    ndkVersion = ndkVersion

    defaultConfig {
        applicationId = "io.github.sudiptacmd.kinora"
        minSdk = 26
        targetSdk = 35
        versionCode = versionCodeProp
        versionName = versionNameProp
        ndk { abiFilters += abis }
    }

    signingConfigs {
        val storeFile = signingValue("storeFile", "KINORA_KEYSTORE")
        if (storeFile != null) {
            create("release") {
                this.storeFile = file(storeFile)
                storePassword = signingValue("storePassword", "KINORA_KEYSTORE_PASSWORD")
                keyAlias = signingValue("keyAlias", "KINORA_KEY_ALIAS") ?: "kinora"
                keyPassword = signingValue("keyPassword", "KINORA_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfigs.findByName("release")?.let { signingConfig = it }
        }
        debug {
            applicationIdSuffix = ".debug"
            versionNameSuffix = "-debug"
        }
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    sourceSets["main"].jniLibs.srcDir(jniLibsDir)

    packaging {
        jniLibs {
            // Keep the libraries uncompressed and page-aligned: smaller installs, faster start, 16 KB devices.
            useLegacyPackaging = false
        }
        resources.excludes += setOf("/META-INF/{AL2.0,LGPL2.1}", "DebugProbesKt.bin")
    }
    lint { warningsAsErrors = false; abortOnError = true }
}

kotlin { jvmToolchain(21) }

// --- Rust: build libkinora_android.so and bundle the FFmpeg libraries it links against. ---
val rustTasks = abis.map { abi ->
    tasks.register<Exec>("buildRust-$abi") {
        group = "rust"
        description = "Build kinora-android for $abi with cargo-ndk"
        workingDir = repoRoot
        val ffmpeg = repoRoot.resolve("third_party/ffmpeg-android/$abi")
        val out = jniLibsDir.get().asFile
        val release = gradle.startParameter.taskNames.any { it.contains("Release", ignoreCase = true) || it.contains("bundle", ignoreCase = true) }
        environment("ANDROID_NDK_HOME", "$sdkDir/ndk/$ndkVersion")
        environment("ANDROID_HOME", sdkDir)
        environment("FFMPEG_DIR", ffmpeg.absolutePath)
        environment("PKG_CONFIG_PATH", "${ffmpeg.absolutePath}/lib/pkgconfig")
        environment("CARGO_TARGET_DIR", repoRoot.resolve("target-android").absolutePath)
        environment("PATH", System.getenv("PATH") + ":" + File(System.getProperty("user.home"), ".cargo/bin"))
        val profile = if (release) listOf("--release") else listOf("--profile", "android-dev")
        commandLine(listOf("cargo", "ndk", "-t", abi, "-P", "26", "-o", out.absolutePath, "build", "-p", "kinora-android") + profile)
        inputs.dir(repoRoot.resolve("crates"))
        inputs.file(repoRoot.resolve("Cargo.lock"))
        outputs.dir(out.resolve(abi))
        doLast {
            copy {
                from(ffmpeg.resolve("lib")) { include("*.so") }
                into(out.resolve(abi))
            }
        }
    }
}
tasks.matching { it.name.startsWith("merge") && it.name.endsWith("JniLibFolders") }.configureEach {
    dependsOn(rustTasks)
}

dependencies {
    implementation(libs.androidx.core.ktx)
    implementation(libs.kotlinx.coroutines.android)
    implementation(libs.androidx.exifinterface)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.ui)
    implementation(libs.compose.foundation)
    implementation(libs.compose.material3)
    implementation(libs.compose.ui.tooling.preview)
    debugImplementation(libs.compose.ui.tooling)
}
