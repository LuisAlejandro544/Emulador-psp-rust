# Estructura del Proyecto (`STRUCTURE.md`)

```text
/
├── .github/workflows/
│   └── build-apk.yml              # CI/CD: Rust 1.100.1 + caché + cargo test + APK Debug firmado
├── scripts/
│   ├── build-rust.sh              # Compila Rust para armeabi-v7a y arm64-v8a con cargo-ndk
│   └── ensure-debug-keystore.sh   # Genera android/app/debug.keystore si no existe
├── rust-toolchain.toml            # Fija Rust 1.100.1 y targets Android 32/64 bits
├── rust-core/
│   ├── Cargo.toml                 # Dependencias Apache-2.0 / MIT / ISC
│   └── src/
│       ├── lib.rs                 # Puente JNI (jni 0.22) + estado compartido Runtime
│       ├── error.rs               # Errores tipados con thiserror
│       ├── memory.rs              # MemoryBus: Scratchpad, VRAM 2MB, RAM 64MB, formatos píxel y code_gen
│       ├── cpu.rs                 # CPU MIPS32r2 + FPU COP1 + caché pre-decodificada 333 MHz
│       ├── vfpu.rs                # Coprocesador vectorial VFPU (COP2): 8 matrices 4x4 y prefijos
│       ├── hle.rs                 # Subsistema HLE (Display, Ctrl, Threads, PRX, Power, IoAsync, GE/Audio)
│       ├── prx_loader.rs          # Analizador ~PSP, descompresor y relocalizador PRX (ET_SCE_RELEXEC)
│       ├── elf_loader.rs          # Cargador ELF32/PRX MIPS con goblin, .lib.ent y .lib.stub
│       ├── video.rs               # Hilo CPU dedicado 333 MHz + EGL/OpenGL ES 3.0/3.2 (glow)
│       ├── disc.rs                # Lector ISO-9660 y extracción de ejecutables/carátulas/disc0:/
│       ├── cso.rs                 # Descompresor de bloques Deflate CISO (flate2)
│       ├── pbp.rs                 # Analizador contenedor PBP (SFO, PNG, DATA.PSP)
│       └── sfo.rs                 # Parser binario PARAM.SFO (\0PSF)
├── android/
│   ├── gradlew                    # Wrapper Gradle multiplataforma
│   ├── build.gradle.kts           # Raíz Gradle (AGP 9.5.3 + Compose + Serialization)
│   ├── gradle/libs.versions.toml  # Catálogo centralizado de versiones
│   └── app/
│       ├── build.gradle.kts       # Configura minSdk 26, ABIs 32/64 bits, firma Debug y scripts .sh
│       └── src/main/
│           ├── AndroidManifest.xml                # Orientación horizontal sensorLandscape
│           └── java/com/novaportable/app/
│               ├── MainActivity.kt                # NavigationRail, SAF y popups modales
│               ├── model/EmulatorModels.kt        # Modelos serializables Kotlin/Rust
│               ├── nativebridge/RustCoreBridge.kt # Declaraciones JNI y decodificación PNG
│               ├── data/GameLibraryRepository.kt  # Escaneo SAF con Coroutines IO
│               └── ui/
│                   ├── EmulatorViewModel.kt       # Estado UI y despacho asíncrono
│                   ├── theme/Theme.kt             # Paleta consola portátil oscura
│                   ├── components/GamePopups.kt   # Popups de detalle y Acerca de
│                   └── screens/
│                       ├── LibraryScreen.kt       # Cuadrícula de carátulas y buscador
│                       ├── EmulatorScreen.kt      # SurfaceView GLES + controles táctiles multi-touch
│                       ├── RustCoreScreen.kt      # Diagnóstico CPU/ABI y benchmarks Rust
│                       └── SettingsScreen.kt      # Ajustes de video, escala y carpeta SAF
├── src/                           # Entorno web mínimo ("Hello World") para Vite/React
├── README.md / ROADMAP.md / STRUCTURE.md / AI_CONTEXT.md / AGENTS.md / README_AI.md
```
