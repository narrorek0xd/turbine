// Generates and verifies Xodus fixtures with the real (Java) Xodus.
// Not a Rust crate. See docs/xodus/REFERENCE.md for the pinned version.
plugins {
    kotlin("jvm") version "2.2.21"
    application
}

val xodusVersion: String by project

repositories {
    mavenCentral()
    // Xodus 3.x is published only to the JetBrains repository.
    maven("https://packages.jetbrains.team/maven/p/xodus/xodus-daily")
}

dependencies {
    implementation("org.jetbrains.xodus:xodus-environment:$xodusVersion")
    implementation("org.jetbrains.xodus:xodus-entity-store:$xodusVersion")
    implementation("org.jetbrains.xodus:xodus-utils:$xodusVersion")
    // Supertypes of Xodus classes (runtime-scoped in the Xodus POM).
    compileOnly("io.github.microutils:kotlin-logging-jvm:3.0.5")
    implementation("org.slf4j:slf4j-simple:2.0.17")
}

kotlin {
    jvmToolchain(21) // Xodus 3.1.x requires Java 21
}

application {
    mainClass.set("turbine.xodus.fixtures.MainKt")
}

tasks.named<JavaExec>("run") {
    workingDir = projectDir
    // `./gradlew run` without --args generates an empty Java environment.
    if (!project.hasProperty("args") && args.isNullOrEmpty()) {
        args("gen-env", "build/fixtures/empty", "empty")
    }
}
