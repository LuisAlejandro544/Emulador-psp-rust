//! Punto de entrada de la biblioteca nativa `nova_portable_core`.
//! Expone funciones JNI seguras (usando `jni` 0.22 `EnvUnowned` + `ThrowRuntimeExAndDefault`)
//! para conectar Kotlin/Compose con el escáner ISO/CSO/PBP, bus de memoria, cargador ELF32/PRX + HLE,
//! hilo dedicado de CPU MIPS32r2 con Delay Slots, salida de video EGL/OpenGL ES 3.0/3.2
//! y salida de audio real Android AAudio en Rust puro (`ndk::audio` + `libatrac` + `nanomp3-core`).

pub mod audio;
pub mod cpu;
pub mod cso;
pub mod disc;
pub mod elf_loader;
pub mod error;
pub mod ge;
pub mod hle;
pub mod memory;
pub mod pbp;
pub mod prx_loader;
pub mod sfo;
pub mod vfpu;
pub mod video;

use std::fs::File;
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::Ordering;

use jni::EnvUnowned;
use jni::errors::ThrowRuntimeExAndDefault;
use jni::objects::{JClass, JObject, JString};
use jni::sys::{jint, jlong};
use serde::Serialize;

use crate::video::SharedEmulatorRuntime;

static RUNTIME: OnceLock<Arc<SharedEmulatorRuntime>> = OnceLock::new();
static MS0_ROOT: OnceLock<Mutex<PathBuf>> = OnceLock::new();

fn global_runtime() -> Arc<SharedEmulatorRuntime> {
    RUNTIME
        .get_or_init(|| Arc::new(SharedEmulatorRuntime::default()))
        .clone()
}

fn global_ms0_root() -> &'static Mutex<PathBuf> {
    MS0_ROOT.get_or_init(|| Mutex::new(std::env::temp_dir().join("novaportable_memstick")))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CoreInfoResponse {
    engine_name: &'static str,
    rust_version: &'static str,
    rust_edition: &'static str,
    target_arch: &'static str,
    pointer_bits: usize,
    supported_formats: [&'static str; 3],
    cpu_architecture: &'static str,
}

fn init_android_logging() {
    #[cfg(target_os = "android")]
    {
        use std::sync::Once;
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            android_logger::init_once(
                android_logger::Config::default()
                    .with_max_level(log::LevelFilter::Info)
                    .with_tag("NovaPortableRust"),
            );
        });
    }
}

/// Devuelve información técnica del núcleo nativo compilado en Rust 1.100.1 y su arquitectura (32 o 64 bits).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeGetCoreInfo<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    init_android_logging();
    unowned_env
        .with_env(|env| -> jni::errors::Result<JString<'local>> {
            let info = CoreInfoResponse {
                engine_name: "NovaPortable Core",
                rust_version: "1.100.1",
                rust_edition: "2024",
                target_arch: std::env::consts::ARCH,
                pointer_bits: usize::BITS as usize,
                supported_formats: ["ISO", "CSO", "PBP"],
                cpu_architecture: "MIPS32r2 + VFPU (COP2) + PRX + Caché 333 MHz",
            };
            let json = serde_json::to_string(&info).unwrap_or_else(|_| "{}".to_string());
            env.new_string(json)
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

/// Inspecciona un juego (.iso, .cso o .pbp) a través de un descriptor duplicado desde Android SAF.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeInspectGameFd<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    fd: jint,
    file_name: JString<'local>,
    file_size_bytes: jlong,
) -> JString<'local> {
    init_android_logging();
    unowned_env
        .with_env(|env| -> jni::errors::Result<JString<'local>> {
            let name: String = file_name.mutf8_chars(env)?.to_str().into_owned();
            let size = file_size_bytes.max(0) as u64;
            let report = unsafe { disc::inspect_raw_fd(fd, &name, size) };
            let json = serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_string());
            env.new_string(json)
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

/// Extrae el ejecutable principal (`DATA.PSP` / `BOOT.BIN`), resuelve stubs HLE en `MemoryBus`
/// e inicia el hilo dedicado `nova-cpu-exec` si el binario es un ELF32 sin cifrar.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeLoadGameFd<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    fd: jint,
) -> JString<'local> {
    init_android_logging();
    unowned_env
        .with_env(|env| -> jni::errors::Result<JString<'local>> {
            let runtime = global_runtime();
            video::stop_cpu_execution(&runtime);

            let report = if fd < 0 {
                elf_loader::LoadedElfReport {
                    loaded: false,
                    encrypted: false,
                    entry_point: "0x00000000".into(),
                    segments_loaded: 0,
                    total_bytes_mapped: 0,
                    stubs_resolved: 0,
                    message: "Descriptor de archivo inválido".into(),
                }
            } else {
                let mut file = unsafe { File::from_raw_fd(fd) };
                let disc_clone = file.try_clone().ok();
                match disc::extract_boot_executable_reader(&mut file) {
                    Ok(exec_bytes) => {
                        let load_res = if let (Ok(mut cpu), Ok(mut hle)) =
                            (runtime.cpu.lock(), runtime.hle.lock())
                        {
                            let res = elf_loader::load_elf32_with_hle(&exec_bytes, &mut cpu, &mut hle);
                            if let Ok(ref rep) = res
                                && rep.loaded
                            {
                                hle.set_disc_file(disc_clone);
                                if let Ok(ms0) = global_ms0_root().lock() {
                                    hle.set_ms0_root(ms0.clone());
                                }
                                if let Ok(mut fb) = runtime.framebuffer_rgba.lock() {
                                    cpu.memory.copy_vram_rgba_480x272(&mut fb);
                                }
                            }
                            Some(res)
                        } else {
                            None
                        };

                        match load_res {
                            Some(Ok(rep)) => {
                                if rep.loaded {
                                    video::start_cpu_execution(runtime.clone());
                                }
                                rep
                            }
                            Some(Err(err)) => elf_loader::LoadedElfReport {
                                loaded: false,
                                encrypted: false,
                                entry_point: "0x00000000".into(),
                                segments_loaded: 0,
                                total_bytes_mapped: 0,
                                stubs_resolved: 0,
                                message: err.to_string(),
                            },
                            None => elf_loader::LoadedElfReport {
                                loaded: false,
                                encrypted: false,
                                entry_point: "0x00000000".into(),
                                segments_loaded: 0,
                                total_bytes_mapped: 0,
                                stubs_resolved: 0,
                                message: "No se pudo bloquear CpuCore/HleState".into(),
                            },
                        }
                    }
                    Err(err) => elf_loader::LoadedElfReport {
                        loaded: false,
                        encrypted: false,
                        entry_point: "0x00000000".into(),
                        segments_loaded: 0,
                        total_bytes_mapped: 0,
                        stubs_resolved: 0,
                        message: err.to_string(),
                    },
                }
            };
            let json = serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_string());
            env.new_string(json)
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

/// Registra claves Kirk / tags `~PSP` desde JSON externo (`kirk_keys.json` de la carpeta de juegos).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeConfigureKirkKeys<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    json_config: JString<'local>,
) -> jint {
    init_android_logging();
    unowned_env
        .with_env(|env| -> jni::errors::Result<jint> {
            let raw: String = json_config.mutf8_chars(env)?.to_str().into_owned();
            match prx_loader::configure_kirk_keys_json(&raw) {
                Ok(count) => Ok(count as jint),
                Err(err) => {
                    log::warn!("No se pudo configurar kirk_keys.json: {err}");
                    Ok(-1)
                }
            }
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

/// Configura la ruta raíz persistente del Memory Stick (`ms0:/`) en el almacenamiento privado Android.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeSetMemstickRoot<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    root_path: JString<'local>,
) {
    init_android_logging();
    let _ = unowned_env.with_env(|env| -> jni::errors::Result<()> {
        let path_str: String = root_path.mutf8_chars(env)?.to_str().into_owned();
        let path = PathBuf::from(path_str);
        let _ = std::fs::create_dir_all(path.join("PSP").join("SAVEDATA"));
        if let Ok(mut guard) = global_ms0_root().lock() {
            *guard = path.clone();
        }
        if let Ok(mut hle) = global_runtime().hle.lock() {
            hle.set_ms0_root(path);
        }
        Ok(())
    });
}

/// Detiene el hilo CPU del juego activo sin destruir la sesión gráfica OpenGL ES.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeStopGame<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
) {
    let _ = unowned_env.with_env(|_env| -> jni::errors::Result<()> {
        video::stop_cpu_execution(&global_runtime());
        Ok(())
    });
}

/// Adjunta una superficie nativa `android.view.Surface` desde `SurfaceView` para renderizar
/// con OpenGL ES 3.2 (fallback automático a OpenGL ES 3.0) sin usar Canvas.
/// En `jni` 0.22, `Env` ya no expone `get_raw()`, por lo que se obtiene el puntero crudo
/// directamente mediante `EnvUnowned::as_raw()` antes de construir `ANativeWindow`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeAttachSurface<'local>(
    unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    surface: JObject<'local>,
) {
    init_android_logging();
    #[cfg(target_os = "android")]
    {
        let env_ptr = unowned_env.as_raw();
        let surface_ptr = surface.as_raw();
        if !env_ptr.is_null()
            && !surface_ptr.is_null()
            && let Some(native_win) = unsafe {
                ndk::native_window::NativeWindow::from_surface(
                    env_ptr as *mut _,
                    surface_ptr as *mut _,
                )
            }
        {
            video::android_gles::attach_native_window(native_win, global_runtime());
        }
    }
    #[cfg(not(target_os = "android"))]
    let _ = (unowned_env, surface);
}

/// Actualiza las dimensiones del viewport OpenGL ES cuando cambia el tamaño del `SurfaceView`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeResizeSurface<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    width: jint,
    height: jint,
) {
    let _ = unowned_env.with_env(|_env| -> jni::errors::Result<()> {
        let rt = global_runtime();
        rt.viewport_width.store(width.max(1) as u32, Ordering::Relaxed);
        rt.viewport_height.store(height.max(1) as u32, Ordering::Relaxed);
        Ok(())
    });
}

/// Libera la ventana nativa y detiene el hilo EGL/GLES al destruir el `SurfaceView`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeDetachSurface<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
) {
    let _ = unowned_env.with_env(|_env| -> jni::errors::Result<()> {
        #[cfg(target_os = "android")]
        video::android_gles::detach_native_window();
        Ok(())
    });
}

/// Actualiza la máscara digital y los ejes analógicos (0..255, centro 128) para lectura en `sceCtrl`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeSetInputState<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    mask: jint,
    analog_x: jint,
    analog_y: jint,
) {
    let _ = unowned_env.with_env(|_env| -> jni::errors::Result<()> {
        let rt = global_runtime();
        rt.input_mask.store(mask as u32, Ordering::Relaxed);
        rt.analog_x.store(analog_x.clamp(0, 255) as u8, Ordering::Relaxed);
        rt.analog_y.store(analog_y.clamp(0, 255) as u8, Ordering::Relaxed);
        Ok(())
    });
}

/// Compatibilidad para actualización simple de máscara de botones digitales.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeSetInputMask<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    mask: jint,
) {
    let _ = unowned_env.with_env(|_env| -> jni::errors::Result<()> {
        global_runtime().input_mask.store(mask as u32, Ordering::Relaxed);
        Ok(())
    });
}

/// Devuelve el estado del backend de video (OpenGL ES 3.2 vs 3.0, GPU y FPS acumulados).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeGetVideoStatus<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    unowned_env
        .with_env(|env| -> jni::errors::Result<JString<'local>> {
            let status = global_runtime()
                .video_status
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let json = serde_json::to_string(&status).unwrap_or_else(|_| "{}".to_string());
            env.new_string(json)
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

/// Ejecuta el autodiagnóstico del núcleo CPU MIPS32r2 en Rust y devuelve el reporte en JSON.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeRunCpuDiagnostic<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    init_android_logging();
    unowned_env
        .with_env(|env| -> jni::errors::Result<JString<'local>> {
            let report = cpu::run_diagnostic_program();
            let json = serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_string());
            env.new_string(json)
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}

/// Ejecuta un benchmark de ciclos MIPS32r2 en Rust con el número de iteraciones indicado.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_novaportable_app_nativebridge_RustCoreBridge_nativeStepCpuBenchmark<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    iterations: jint,
) -> JString<'local> {
    init_android_logging();
    unowned_env
        .with_env(|env| -> jni::errors::Result<JString<'local>> {
            let report = cpu::run_step_benchmark(iterations.max(1_000) as u32);
            let json = serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_string());
            env.new_string(json)
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}
