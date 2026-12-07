import java.util.Properties

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.android)
    alias(libs.plugins.kotlin.compose)
}

val repoRoot = rootDir.parentFile
val abis = (findProperty("kinora.abis") as String).split(",").map { it.trim() }.filter { it.isNotEmpty() }

// Version: the Cargo workspace version is the single source of truth (-Pkinora.versionName / -Pkinora.versionCode
// override it). versionCode must only ever grow, because Android refuses to update to a lower one:
//   code = (major * 10000 + minor * 100 + patch) * 100 + stage
// with stage 99 for a final release, 80 + n for rc.n, 60 + n for beta.n, 40 + n for alpha.n (n capped at 19) and 20
// for any other pre-release tag. 0.6.0 -> 60099, 0.6.1-rc.2 -> 60182, 1.0.0 -> 1000099. Every version above the
// shipped v0.5.0-beta (versionCode 500, the old "major*10000+minor*100+patch" default) is larger.
val cargoVersion: String = run {
    val toml = repoRoot.resolve("Cargo.toml").readText()
    val section = Regex("""(?s)\[workspace\.package](.*?)(?:\n\[|\z)""").find(toml)?.groupValues?.get(1)
        ?: error("Cargo.toml has no [workspace.package]")
    Regex("""(?m)^version\s*=\s*"([^"]+)"""").find(section)?.groupValues?.get(1)
        ?: error("[workspace.package] has no version")
}
fun versionCodeFor(version: String): Int {
    val m = Regex("""^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$""").matchEntire(version)
        ?: error("version '$version' is not X.Y.Z[-pre]")
    val (major, minor, patch) = m.groupValues.drop(1).take(3).map { it.toInt() }
    require(major < 200 && minor < 100 && patch < 100) { "version '$version' overflows the versionCode scheme" }
    val pre = m.groupValues[4]
    val stage = if (pre.isEmpty()) 99 else {
        val n = Regex("""(\d+)""").find(pre)?.groupValues?.get(1)?.toInt()?.coerceAtMost(19) ?: 0
        when {
            pre.startsWith("rc") -> 80 + n
            pre.startsWith("beta") -> 60 + n
            pre.startsWith("alpha") -> 40 + n
            else -> 20
        }
    }
    return (major * 10000 + minor * 100 + patch) * 100 + stage
}
val versionNameProp = (findProperty("kinora.versionName") as String?) ?: cargoVersion
val versionCodeProp = (findProperty("kinora.versionCode") as String?)?.toInt() ?: versionCodeFor(versionNameProp)

val localProps = Properties().apply {
    val f = rootDir.resolve("local.properties")
    if (f.exists()) f.inputStream().use { load(it) }
}
val sdkDir = localProps.getProperty("sdk.dir") ?: System.getenv("ANDROID_HOME") ?: ""
val ndkVersion = "29.0.14206865"
val jniLibsDir = layout.buildDirectory.dir("rustJniLibs")
val licenseAssetsDir = layout.buildDirectory.dir("generated/licenseAssets")

// Release signing comes from the environment (CI) or ~/.kinora-signing/signing.properties; never from the repo.
val signing = Properties().apply {
    val f = File(System.getProperty("user.home"), ".kinora-signing/signing.properties")
    if (f.exists()) f.inputStream().use { load(it) }
}
fun signingValue(key: String, env: String): String? =
    System.getenv(env)?.takeIf { it.isNotEmpty() } ?: signing.getProperty(key)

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
    sourceSets["main"].assets.srcDir(licenseAssetsDir)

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
        // Rebuilt FFmpeg libs must re-trigger the copy below, or stale .so files get packaged.
        inputs.dir(ffmpeg.resolve("lib"))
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

// LGPL notices travel inside the APK (assets/licenses/), like the desktop packages' licenses folder.
val licenseAssets = tasks.register<Copy>("generateLicenseAssets") {
    val ffmpeg = repoRoot.resolve("third_party/ffmpeg-android/${abis.first()}")
    into(licenseAssetsDir.map { it.dir("licenses") })
    from(repoRoot.resolve("LICENSE"))
    from(repoRoot.resolve("THIRD_PARTY_NOTICES.md"))
    from(repoRoot.resolve("packaging/common/FFMPEG-SOURCE-OFFER.txt"))
    from(ffmpeg.resolve("COPYING.LGPLv2.1")) { rename { "FFMPEG-LICENSE.txt" } }
    from(ffmpeg.resolve("LIBVPX-LICENSE.txt"))
    from(ffmpeg.resolve("FFMPEG-BUILD-INFO.txt"))
}
// Lint reads the asset directories too, so it must wait for the generated files.
tasks.matching {
    (it.name.startsWith("merge") && it.name.endsWith("Assets")) || it.name.contains("lint", ignoreCase = true)
}.configureEach {
    dependsOn(licenseAssets)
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
