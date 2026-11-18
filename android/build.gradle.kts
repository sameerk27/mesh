plugins {
    id("com.android.application") version "8.11.1" apply false
    id("org.jetbrains.kotlin.android") version "2.2.0" apply false
    id("org.jetbrains.kotlin.plugin.compose") version "2.2.0" apply false
}

// Keep build output out of synced folders (OneDrive drops desktop.ini files
// into it and breaks incremental builds): MESH_ANDROID_BUILD_DIR=C:/somewhere
System.getenv("MESH_ANDROID_BUILD_DIR")?.takeIf { it.isNotBlank() }?.let { root ->
    allprojects { layout.buildDirectory.set(file("$root/${project.name}")) }
}
