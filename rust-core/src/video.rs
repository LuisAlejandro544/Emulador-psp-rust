//! Backend de video y runtime multi-hilo en Rust:
//! - Hilo CPU (`nova-cpu-exec`): ejecuta lotes de alto rendimiento MIPS32r2 + FPU + HLE SYSCALLs
//!   sin bloquear el hilo gráfico y vuelca los frames VRAM hacia un framebuffer compartido RGBA8888.
//! - Hilo GPU (`nova-gles-render`): toma `ANativeWindow` desde `SurfaceView` (sin `Canvas`),
//!   inicializa EGL + OpenGL ES 3.2 (con fallback automático a 3.0) mediante `glow` y sube
//!   el framebuffer compartido respetando la relación de aspecto panorámica 16:9.

use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use serde::Serialize;

use crate::cpu::{CpuCore, CpuStepOutcome};
use crate::hle::{HleState, SyscallAction};
use crate::memory::{SCREEN_HEIGHT, SCREEN_WIDTH};

const TARGET_FRAME_DURATION: Duration = Duration::from_micros(16_667);

/// Estado reportado a la interfaz Kotlin sobre la sesión OpenGL ES activa.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoStatus {
    pub active: bool,
    pub detected_api: String,
    pub gl_version: String,
    pub gl_renderer: String,
    pub viewport_width: i32,
    pub viewport_height: i32,
    pub frames_rendered: u64,
}

impl Default for VideoStatus {
    fn default() -> Self {
        Self {
            active: false,
            detected_api: "OpenGL ES 3.0 / 3.2 (en espera)".into(),
            gl_version: "-".into(),
            gl_renderer: "-".into(),
            viewport_width: 480,
            viewport_height: 272,
            frames_rendered: 0,
        }
    }
}

/// Estado compartido seguro entre JNI, el hilo dedicado de CPU (`nova-cpu-exec`)
/// y el hilo dedicado de render OpenGL ES (`nova-gles-render`).
pub struct SharedEmulatorRuntime {
    pub cpu: Mutex<CpuCore>,
    pub hle: Mutex<HleState>,
    pub framebuffer_rgba: Mutex<Vec<u8>>,
    pub video_status: Mutex<VideoStatus>,
    pub input_mask: AtomicU32,
    pub analog_x: AtomicU8,
    pub analog_y: AtomicU8,
    pub is_game_running: AtomicBool,
    pub viewport_width: AtomicU32,
    pub viewport_height: AtomicU32,
    cpu_exec_session: Mutex<Option<CpuExecSession>>,
}

struct CpuExecSession {
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl CpuExecSession {
    fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for CpuExecSession {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Default for SharedEmulatorRuntime {
    fn default() -> Self {
        Self {
            cpu: Mutex::new(CpuCore::new()),
            hle: Mutex::new(HleState::new()),
            framebuffer_rgba: Mutex::new(vec![0u8; SCREEN_WIDTH * SCREEN_HEIGHT * 4]),
            video_status: Mutex::new(VideoStatus::default()),
            input_mask: AtomicU32::new(0),
            analog_x: AtomicU8::new(128),
            analog_y: AtomicU8::new(128),
            is_game_running: AtomicBool::new(false),
            viewport_width: AtomicU32::new(480),
            viewport_height: AtomicU32::new(272),
            cpu_exec_session: Mutex::new(None),
        }
    }
}

/// Inicia el hilo dedicado de ejecución CPU + HLE desacoplado de OpenGL ES y arranca AAudio.
pub fn start_cpu_execution(runtime: Arc<SharedEmulatorRuntime>) {
    stop_cpu_execution(&runtime);

    if let Ok(mut hle) = runtime.hle.lock() {
        hle.audio.start_output();
    }

    runtime.is_game_running.store(true, Ordering::SeqCst);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop_flag);
    let rt_clone = Arc::clone(&runtime);

    let handle = thread::Builder::new()
        .name("nova-cpu-exec".into())
        .spawn(move || {
            let mut local_rgba = vec![0u8; SCREEN_WIDTH * SCREEN_HEIGHT * 4];

            while !stop_clone.load(Ordering::Relaxed)
                && rt_clone.is_game_running.load(Ordering::Relaxed)
            {
                let frame_start = Instant::now();
                let mut halted = false;

                if let (Ok(mut cpu), Ok(mut hle)) = (rt_clone.cpu.lock(), rt_clone.hle.lock()) {
                    hle.on_frame_tick(&mut cpu);
                    let mask = rt_clone.input_mask.load(Ordering::Relaxed);
                    let ax = rt_clone.analog_x.load(Ordering::Relaxed);
                    let ay = rt_clone.analog_y.load(Ordering::Relaxed);
                    let budget = cpu.frame_cycle_budget();
                    let mut executed = 0u64;

                    if hle.is_active_thread_waiting() {
                        cpu.advance_idle_cycles(budget);
                    } else {
                        while executed < budget {
                            let chunk = (budget - executed).min(50_000);
                            let mut yielded = false;
                            for _ in 0..chunk {
                                if hle.is_active_thread_waiting() {
                                    cpu.advance_idle_cycles(budget.saturating_sub(executed));
                                    yielded = true;
                                    break;
                                }
                                executed += 1;
                                match cpu.step_with_syscall() {
                                    CpuStepOutcome::Continue => {}
                                    CpuStepOutcome::Halted => {
                                        halted = true;
                                        break;
                                    }
                                    CpuStepOutcome::Syscall(code) => {
                                        match hle.dispatch_syscall(code, &mut cpu, mask, ax, ay) {
                                            SyscallAction::Continue => {}
                                            SyscallAction::YieldFrame => {
                                                cpu.advance_idle_cycles(budget.saturating_sub(executed));
                                                yielded = true;
                                                break;
                                            }
                                            SyscallAction::Halt => {
                                                halted = true;
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                            if !halted && !yielded {
                                hle.maybe_preempt_quantum(&mut cpu);
                            }
                            if halted || yielded || frame_start.elapsed() >= Duration::from_millis(14) {
                                break;
                            }
                        }
                    }

                    cpu.memory.copy_vram_rgba_480x272(&mut local_rgba);
                }

                if let Ok(mut fb) = rt_clone.framebuffer_rgba.lock() {
                    fb.copy_from_slice(&local_rgba);
                }

                if halted {
                    rt_clone.is_game_running.store(false, Ordering::SeqCst);
                    break;
                }

                let elapsed = frame_start.elapsed();
                if elapsed < TARGET_FRAME_DURATION {
                    thread::sleep(TARGET_FRAME_DURATION - elapsed);
                }
            }
        })
        .ok();

    if let Ok(mut guard) = runtime.cpu_exec_session.lock() {
        *guard = Some(CpuExecSession {
            stop_flag,
            join_handle: handle,
        });
    }
}

/// Detiene limpiamente el hilo de ejecución CPU y la salida AAudio sin destruir OpenGL ES.
pub fn stop_cpu_execution(runtime: &SharedEmulatorRuntime) {
    runtime.is_game_running.store(false, Ordering::SeqCst);
    if let Ok(mut guard) = runtime.cpu_exec_session.lock()
        && let Some(mut session) = guard.take()
    {
        session.stop();
    }
    if let Ok(mut hle) = runtime.hle.lock() {
        hle.audio.stop_output();
    }
}

#[cfg(target_os = "android")]
pub mod android_gles {
    use std::ffi::c_void;
    use std::sync::{Arc, Mutex};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use glow::HasContext;
    use khronos_egl as egl;
    use ndk::native_window::NativeWindow;

    use crate::memory::{MemoryBus, SCREEN_HEIGHT, SCREEN_WIDTH};
    use super::SharedEmulatorRuntime;

    const VERTEX_SHADER_300_ES: &str = r#"#version 300 es
out vec2 v_uv;
void main() {
    vec2 pos = vec2((gl_VertexID == 1) ? 3.0 : -1.0, (gl_VertexID == 2) ? 3.0 : -1.0);
    v_uv = vec2((pos.x + 1.0) * 0.5, 1.0 - (pos.y + 1.0) * 0.5);
    gl_Position = vec4(pos, 0.0, 1.0);
}
"#;

    const FRAGMENT_SHADER_300_ES: &str = r#"#version 300 es
precision mediump float;
in vec2 v_uv;
uniform sampler2D u_vram_tex;
out vec4 frag_color;
void main() {
    if (v_uv.x < 0.0 || v_uv.x > 1.0 || v_uv.y < 0.0 || v_uv.y > 1.0) {
        frag_color = vec4(0.03, 0.05, 0.09, 1.0);
    } else {
        frag_color = texture(u_vram_tex, v_uv);
    }
}
"#;

    pub struct RenderSession {
        stop_flag: Arc<AtomicBool>,
        join_handle: Option<JoinHandle<()>>,
    }

    impl RenderSession {
        pub fn stop(&mut self) {
            self.stop_flag.store(true, Ordering::SeqCst);
            if let Some(handle) = self.join_handle.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for RenderSession {
        fn drop(&mut self) {
            self.stop();
        }
    }

    static ACTIVE_SESSION: Mutex<Option<RenderSession>> = Mutex::new(None);

    pub fn attach_native_window(
        window: NativeWindow,
        runtime: Arc<SharedEmulatorRuntime>,
    ) {
        detach_native_window();

        let width = window.width().max(1) as u32;
        let height = window.height().max(1) as u32;
        runtime.viewport_width.store(width, Ordering::Relaxed);
        runtime.viewport_height.store(height, Ordering::Relaxed);

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);

        let handle = thread::Builder::new()
            .name("nova-gles-render".into())
            .spawn(move || {
                if let Err(err) = run_gles_render_loop(window, runtime.clone(), stop_clone) {
                    log::error!("Error en hilo EGL/OpenGL ES: {err}");
                    if let Ok(mut st) = runtime.video_status.lock() {
                        st.active = false;
                        st.detected_api = format!("Error GLES: {err}");
                    }
                }
            })
            .ok();

        if let Ok(mut guard) = ACTIVE_SESSION.lock() {
            *guard = Some(RenderSession {
                stop_flag,
                join_handle: handle,
            });
        }
    }

    pub fn detach_native_window() {
        if let Ok(mut guard) = ACTIVE_SESSION.lock()
            && let Some(mut session) = guard.take()
        {
            session.stop();
        }
    }

    fn compute_aspect_viewport(vw: i32, vh: i32) -> (i32, i32, i32, i32) {
        let target_aspect = SCREEN_WIDTH as f32 / SCREEN_HEIGHT as f32;
        let view_aspect = (vw as f32) / (vh.max(1) as f32);
        if view_aspect > target_aspect {
            let draw_h = vh;
            let draw_w = ((vh as f32) * target_aspect).round() as i32;
            let x = (vw - draw_w) / 2;
            (x, 0, draw_w.max(1), draw_h.max(1))
        } else {
            let draw_w = vw;
            let draw_h = ((vw as f32) / target_aspect).round() as i32;
            let y = (vh - draw_h) / 2;
            (0, y, draw_w.max(1), draw_h.max(1))
        }
    }

    fn run_gles_render_loop(
        window: NativeWindow,
        runtime: Arc<SharedEmulatorRuntime>,
        stop_flag: Arc<AtomicBool>,
    ) -> Result<(), String> {
        let egl_lib = unsafe { libloading::Library::new("libEGL.so") }
            .map_err(|e| format!("No se pudo cargar libEGL.so: {e}"))?;
        let egl = unsafe { egl::DynamicInstance::<egl::EGL1_4>::load_required_from(egl_lib) }
            .map_err(|e| format!("No se pudieron cargar símbolos EGL: {e}"))?;

        let display = unsafe { egl.get_display(egl::DEFAULT_DISPLAY) }
            .ok_or_else(|| "eglGetDisplay retornó null".to_string())?;
        egl.initialize(display)
            .map_err(|e| format!("eglInitialize falló: {e}"))?;
        egl.bind_api(egl::OPENGL_ES_API)
            .map_err(|e| format!("eglBindAPI(OPENGL_ES_API) falló: {e}"))?;

        let config_es3 = [
            egl::SURFACE_TYPE, egl::WINDOW_BIT,
            egl::RENDERABLE_TYPE, egl::OPENGL_ES3_BIT,
            egl::RED_SIZE, 8,
            egl::GREEN_SIZE, 8,
            egl::BLUE_SIZE, 8,
            egl::ALPHA_SIZE, 8,
            egl::NONE,
        ];
        let config_es2_fallback = [
            egl::SURFACE_TYPE, egl::WINDOW_BIT,
            egl::RENDERABLE_TYPE, egl::OPENGL_ES2_BIT,
            egl::RED_SIZE, 8,
            egl::GREEN_SIZE, 8,
            egl::BLUE_SIZE, 8,
            egl::ALPHA_SIZE, 8,
            egl::NONE,
        ];

        let config = egl
            .choose_first_config(display, &config_es3)
            .ok()
            .flatten()
            .or_else(|| egl.choose_first_config(display, &config_es2_fallback).ok().flatten())
            .ok_or_else(|| "No hay configuración EGL compatible".to_string())?;

        let attribs_32 = [
            egl::CONTEXT_MAJOR_VERSION, 3,
            egl::CONTEXT_MINOR_VERSION, 2,
            egl::NONE,
        ];
        let attribs_30 = [
            egl::CONTEXT_MAJOR_VERSION, 3,
            egl::CONTEXT_MINOR_VERSION, 0,
            egl::NONE,
        ];
        let attribs_legacy = [egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE];

        let context = if let Ok(ctx) = egl.create_context(display, config, None, &attribs_32) {
            ctx
        } else if let Ok(ctx) = egl.create_context(display, config, None, &attribs_30) {
            ctx
        } else {
            egl.create_context(display, config, None, &attribs_legacy)
                .map_err(|e| format!("eglCreateContext ES 3.0 falló: {e}"))?
        };

        let egl_surface = unsafe {
            egl.create_window_surface(
                display,
                config,
                window.ptr().as_ptr() as egl::NativeWindowType,
                None,
            )
        }
        .map_err(|e| format!("eglCreateWindowSurface falló: {e}"))?;

        egl.make_current(display, Some(egl_surface), Some(egl_surface), Some(context))
            .map_err(|e| format!("eglMakeCurrent falló: {e}"))?;
        let _ = egl.swap_interval(display, 1);

        let gles_lib = unsafe { libloading::Library::new("libGLESv3.so") }.ok();
        let gl = unsafe {
            glow::Context::from_loader_function_cstr(|sym| {
                if let Ok(name) = sym.to_str()
                    && let Some(p) = egl.get_proc_address(name)
                {
                    return p as *const c_void;
                }
                if let Some(ref lib) = gles_lib
                    && let Ok(func) = lib.get::<*const c_void>(sym.to_bytes_with_nul())
                {
                    return *func;
                }
                std::ptr::null()
            })
        };

        let gl_version = unsafe { gl.get_parameter_string(glow::VERSION) };
        let gl_renderer = unsafe { gl.get_parameter_string(glow::RENDERER) };
        let detected_label = if gl_version.contains("3.2") {
            "OpenGL ES 3.2".to_string()
        } else if gl_version.contains("3.1") {
            "OpenGL ES 3.1 (base 3.0)".to_string()
        } else {
            "OpenGL ES 3.0".to_string()
        };

        if let Ok(mut st) = runtime.video_status.lock() {
            st.active = true;
            st.detected_api = detected_label;
            st.gl_version = gl_version;
            st.gl_renderer = gl_renderer;
        }

        let program = unsafe { compile_shader_program(&gl)? };
        let vao = unsafe { gl.create_vertex_array().map_err(|e| e.to_string())? };
        let tex = unsafe { gl.create_texture().map_err(|e| e.to_string())? };

        let mut rgba_scratch = vec![0u8; SCREEN_WIDTH * SCREEN_HEIGHT * 4];
        let mut idle_bus = MemoryBus::new();

        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                SCREEN_WIDTH as i32,
                SCREEN_HEIGHT as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&rgba_scratch)),
            );
        }

        let mut tick: u32 = 0;
        while !stop_flag.load(Ordering::Relaxed) {
            let vw = runtime.viewport_width.load(Ordering::Relaxed).max(1) as i32;
            let vh = runtime.viewport_height.load(Ordering::Relaxed).max(1) as i32;

            if runtime.is_game_running.load(Ordering::Relaxed) {
                if let Ok(fb) = runtime.framebuffer_rgba.lock() {
                    rgba_scratch.copy_from_slice(&fb);
                }
            } else {
                // Si el juego terminó o aún no inicia, mostrar patrón de diagnóstico sin bloquear la CPU
                idle_bus.draw_vram_diagnostic_frame(tick);
                idle_bus.copy_vram_rgba_480x272(&mut rgba_scratch);
            }

            let (vx, vy, vdraw_w, vdraw_h) = compute_aspect_viewport(vw, vh);

            unsafe {
                gl.viewport(0, 0, vw, vh);
                gl.clear_color(0.02, 0.04, 0.07, 1.0);
                gl.clear(glow::COLOR_BUFFER_BIT);

                gl.viewport(vx, vy, vdraw_w, vdraw_h);
                gl.use_program(Some(program));
                gl.bind_vertex_array(Some(vao));
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    SCREEN_WIDTH as i32,
                    SCREEN_HEIGHT as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&rgba_scratch)),
                );
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
            }

            let _ = egl.swap_buffers(display, egl_surface);
            tick = tick.wrapping_add(1);

            if let Ok(mut st) = runtime.video_status.lock() {
                st.viewport_width = vw;
                st.viewport_height = vh;
                st.frames_rendered = tick as u64;
            }

            thread::sleep(Duration::from_millis(16));
        }

        unsafe {
            gl.delete_texture(tex);
            gl.delete_vertex_array(vao);
            gl.delete_program(program);
        }
        let _ = egl.make_current(display, None, None, None);
        let _ = egl.destroy_surface(display, egl_surface);
        let _ = egl.destroy_context(display, context);
        let _ = egl.terminate(display);

        if let Ok(mut st) = runtime.video_status.lock() {
            st.active = false;
        }
        Ok(())
    }

    unsafe fn compile_shader_program(gl: &glow::Context) -> Result<glow::Program, String> {
        unsafe {
            let vs = gl.create_shader(glow::VERTEX_SHADER).map_err(|e| e.to_string())?;
            gl.shader_source(vs, VERTEX_SHADER_300_ES);
            gl.compile_shader(vs);
            if !gl.get_shader_compile_status(vs) {
                let log = gl.get_shader_info_log(vs);
                gl.delete_shader(vs);
                return Err(format!("Vertex shader error: {log}"));
            }

            let fs = gl.create_shader(glow::FRAGMENT_SHADER).map_err(|e| e.to_string())?;
            gl.shader_source(fs, FRAGMENT_SHADER_300_ES);
            gl.compile_shader(fs);
            if !gl.get_shader_compile_status(fs) {
                let log = gl.get_shader_info_log(fs);
                gl.delete_shader(vs);
                gl.delete_shader(fs);
                return Err(format!("Fragment shader error: {log}"));
            }

            let prog = gl.create_program().map_err(|e| e.to_string())?;
            gl.attach_shader(prog, vs);
            gl.attach_shader(prog, fs);
            gl.link_program(prog);
            gl.delete_shader(vs);
            gl.delete_shader(fs);

            if !gl.get_program_link_status(prog) {
                let log = gl.get_program_info_log(prog);
                gl.delete_program(prog);
                return Err(format!("Program link error: {log}"));
            }

            Ok(prog)
        }
    }
}
