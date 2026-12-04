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
│       ├── lib.rs                 # Puente JNI (jni 0.22, kirk_keys, ms0_root), módulo audio y Runtime
│       ├── audio.rs               # AAudio en Rust puro (ndk::audio + ringbuf), SasCore/VAG, ATRAC3+, MP3 y PSMF/MPEG
│       ├── error.rs               # Errores tipados con thiserror
│       ├── memory.rs              # MemoryBus: Scratchpad, VRAM 2MB, RAM 64MB, formatos píxel y code_gen
│       ├── cpu.rs                 # CPU MIPS32r2 + FPU COP1 + caché pre-decodificada 333 MHz
│       ├── vfpu.rs                # Coprocesador vectorial VFPU (COP2): 8 matrices 4x4 y prefijos
│       ├── ge.rs                  # Motor gráfico GE: cola Display Lists, matrices 3D, CLUT T4/T8 y VRAM
│       ├── hle.rs                 # Subsistema HLE comercial (Sync, RTC, SubIntr, PRX, Audio/Códecs, ms0:/, Diagnósticos)
│       ├── prx_loader.rs          # Motor Kirk ~PSP (CMD1/4/5/7/8/10/11/14, tags 0..3), KL4E/RLZ/gzip y PRX reloc
│       ├── elf_loader.rs          # Cargador ELF32/PRX MIPS con span PT_LOAD exacto, .lib.ent y .lib.stub
│       ├── video.rs               # Hilo CPU + preempción + lifecycle AAudio + EGL/OpenGL ES 3.0/3.2 (glow)
│       ├── disc.rs                # DiscImage ISO/CSO en streaming real (caché dir, BOOT.BIN/EBOOT.BIN)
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
│           ├── res/values/themes.xml              # Fondo #0A0F17 y barras transparentes para cutouts
│           └── java/com/novaportable/app/
│               ├── MainActivity.kt                # Edge-to-edge safeDrawing, NavigationRail y popups
│               ├── model/EmulatorModels.kt        # Modelos serializables Kotlin/Rust
│               ├── nativebridge/RustCoreBridge.kt # Declaraciones JNI (kirk_keys, ms0_root) y PNG
│               ├── data/GameLibraryRepository.kt  # Escaneo SAF + carga de kirk_keys.json en Dispatchers.IO
│               └── ui/
│                   ├── EmulatorViewModel.kt       # Estado UI, inicialización ms0:/ y despacho asíncrono
│                   ├── theme/Theme.kt             # Paleta consola portátil oscura
│                   ├── components/GamePopups.kt   # Popups desplazables de detalle y Acerca de
│                   └── screens/
│                       ├── LibraryScreen.kt       # Barra superior responsiva, cuadrícula de carátulas y buscador
│                       ├── EmulatorScreen.kt      # SurfaceView GLES + controles táctiles multi-touch
│                       ├── RustCoreScreen.kt      # Diagnóstico CPU/ABI y benchmarks Rust responsivos
│                       └── SettingsScreen.kt      # Ajustes de video, escala y carpeta SAF
├── src/                           # Entorno web mínimo ("Hello World") para Vite/React
├── README.md / ROADMAP.md / STRUCTURE.md / AI_CONTEXT.md / AGENTS.md / README_AI.md
```
