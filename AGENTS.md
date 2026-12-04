# AGENTS.md — Reglas para Agentes de Desarrollo

1. **Idioma y claridad:** Mantener comentarios explicativos claros en cada módulo Rust y Kotlin describiendo la lógica del archivo.
2. **Compilación obligatoria de Rust en Gradle:** No desactivar `buildRustCore` ni crear respaldos en Kotlin para funciones que pertenecen a Rust (lectura ISO/CSO/PBP, ELF32, CPU MIPS32r2 o renderizado OpenGL ES).
3. **Soporte dual 32/64 bits:** Todo cambio nativo debe compilar tanto para `armv7-linux-androideabi` (`armeabi-v7a`) como para `aarch64-linux-android` (`arm64-v8a`).
4. **Video sin Canvas:** La pantalla del emulador debe usar `SurfaceView` + `ANativeWindow` + EGL/OpenGL ES (3.0/3.2) en Rust. Prohibido dibujar frames mediante `android.graphics.Canvas`.
5. **Formato horizontal y UI modular:** Mantener `sensorLandscape` en Android y conservar pantallas separadas (`LibraryScreen`, `EmulatorScreen`, `RustCoreScreen`, `SettingsScreen`) evitando mezclar todo en una sola vista. No cambiar el diseño ni iconos existentes salvo petición explícita.
6. **Pruebas y entorno CI:** En entornos sin `cargo`/`gradle`, respetar el workflow `.github/workflows/build-apk.yml` (que ejecuta `cargo fetch`, `cargo check`, `cargo test`, `cargo clean` y `assembleDebug` con caché y firma Debug).
7. **Licencias limpias:** Verificar que cualquier nuevo crate o librería Android use licencia permisiva (MIT / Apache-2.0 / BSD / ISC).
8. **Entorno web:** Mantener `/src` minimalista con `"Hello World"` salvo instrucción contraria del usuario.
