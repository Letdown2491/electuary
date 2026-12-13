plugins {
    id("com.android.library") version "9.5.3"
    `maven-publish`
}

group = "xyz.electuary"
// The bindings and the Rust crates always share a version.
version = file("../Cargo.toml").readLines().first { it.startsWith("version = ") }.split('"')[1]

android {
    namespace = "xyz.electuary"
    compileSdk = 35

    defaultConfig {
        minSdk = 26
        consumerProguardFiles("consumer-rules.pro")
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    // Both written by generate.sh.
    sourceSets.named("main") {
        kotlin.directories.add("generated/kotlin")
        jniLibs.directories.add("generated/jniLibs")
    }

    publishing {
        singleVariant("release") { withSourcesJar() }
    }
}

dependencies {
    // `api`, because the bindings' suspend functions and native library need both at run time.
    api("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.11.0")
    api("net.java.dev.jna:jna:5.19.1@aar")

    testImplementation("junit:junit:4.13.2")
    // The same JNA, with the native parts for this computer instead of Android's.
    testImplementation("net.java.dev.jna:jna:5.19.1")
}

tasks.withType<Test>().configureEach {
    systemProperty("jna.library.path", file("generated/host").path)
    inputs.dir("generated/host")
    // The devnet test needs a node and a server, so it only runs from tools/devnet-e2e.sh.
    inputs.property("devnet", providers.environmentVariable("ELECTUARY_DEVNET").orElse(""))
    testLogging {
        events("passed", "failed", "skipped")
        showStandardStreams = true
        exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL
    }
}

// `./gradlew publish` writes a small Maven repository to build/repo.
publishing {
    publications {
        register<MavenPublication>("release") {
            artifactId = "electuary-android"
            afterEvaluate { from(components["release"]) }
            pom {
                name = "Electuary for Android"
                description = "Private light-wallet library for Scruple"
                url = "https://electuary.xyz"
                licenses { license { name = "MIT"; url = "https://opensource.org/license/mit" } }
                scm { url = "https://github.com/Letdown2491/electuary" }
            }
        }
    }
    repositories {
        maven {
            name = "local"
            url = uri(layout.buildDirectory.dir("repo"))
        }
    }
}

// `generate.sh --tests-only` leaves the phone's library out, and without this check an app would
// still build, then crash when it starts.
val checkNative = tasks.register("checkNative") {
    val library = file("generated/jniLibs/arm64-v8a/libelectuary_mobile.so")
    doLast {
        check(library.exists()) { "The native library is missing. Build it with kotlin/generate.sh." }
    }
}
tasks.configureEach {
    if (Regex("(copy|merge).*JniLib.*").matches(name)) dependsOn(checkNative)
}
