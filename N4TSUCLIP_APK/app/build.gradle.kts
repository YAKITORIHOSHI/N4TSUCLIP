plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
}

val repository = rootProject.projectDir.parentFile
val nativeLibraries = layout.buildDirectory.dir("generated/nativeLibs")
val mobileAssetsDir = layout.buildDirectory.dir("generated/sharedRes")
val buildRust = tasks.register<Exec>("buildRust") {
    inputs.files(
        repository.resolve("Cargo.toml"), repository.resolve("Cargo.lock"),
        repository.resolve("supabase/.env.local"),
        rootProject.file("build-native.sh"),
        fileTree(repository.resolve("crates/android")),
        fileTree(repository.resolve("crates/core")),
    )
    inputs.property("supabaseUrl", providers.environmentVariable("N4TSUCLIP_SUPABASE_URL").orElse(""))
    inputs.property("supabasePublishableKey", providers.environmentVariable("N4TSUCLIP_SUPABASE_PUBLISHABLE_KEY").orElse(""))
    outputs.dir(nativeLibraries)
    commandLine("bash", rootProject.file("build-native.sh"), nativeLibraries.get().asFile)
}
val syncSharedResources = tasks.register<Sync>("syncSharedResources") {
    into(mobileAssetsDir)
    into("font") {
        from(repository.resolve("src/fonts/Montserrat/static"))
        include("Montserrat-Regular.ttf", "Montserrat-Bold.ttf")
        rename { it.lowercase().replace('-', '_') }
    }
    into("drawable-nodpi") {
        from(repository.resolve("crates/app/assets"))
        include("n4tsuclip.png", "reactions.png")
    }
    into("raw") {
        from(repository.resolve("src/fonts/Montserrat/OFL.txt"))
        rename { "montserrat_ofl.txt" }
    }
}

android {
    namespace = "com.n4tsu.clip"
    compileSdk {
        version = release(37)
    }

    defaultConfig {
        applicationId = "com.n4tsu.clip"
        minSdk = 24
        targetSdk = 37
        versionCode = 109
        versionName = "0.1.9"
        ndk.abiFilters.addAll(listOf("arm64-v8a", "armeabi-v7a", "x86_64"))

        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }

    buildTypes {
        release {
            optimization.enable = false
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_11
        targetCompatibility = JavaVersion.VERSION_11
    }
    buildFeatures {
        compose = true
    }
    sourceSets["main"].jniLibs.directories.add(nativeLibraries.get().asFile.absolutePath)
    sourceSets["main"].res.directories.add(mobileAssetsDir.get().asFile.absolutePath)
}

tasks.named("preBuild").configure {
    dependsOn(buildRust, syncSharedResources)
}

dependencies {
    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.compose.material3)
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.compose.ui.graphics)
    implementation(libs.androidx.compose.ui.tooling.preview)
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.lifecycle.runtime.ktx)
    testImplementation(libs.junit)
    androidTestImplementation(platform(libs.androidx.compose.bom))
    androidTestImplementation(libs.androidx.compose.ui.test.junit4)
    androidTestImplementation(libs.androidx.espresso.core)
    androidTestImplementation(libs.androidx.junit)
    debugImplementation(libs.androidx.compose.ui.test.manifest)
    debugImplementation(libs.androidx.compose.ui.tooling)
}
