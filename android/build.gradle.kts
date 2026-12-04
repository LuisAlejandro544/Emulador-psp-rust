// Archivo raíz de configuración Gradle. Declara los plugins sin aplicarlos directamente.
plugins {
    alias(libs.plugins.android.application) apply false
    alias(libs.plugins.compose.compiler) apply false
    alias(libs.plugins.kotlin.serialization) apply false
}
