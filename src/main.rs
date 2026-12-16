#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct FrameBuffer {
    pixels: Vec<u8>,
    width: usize,
    height: usize,
    dirty: bool,
}

struct MediaEngine {
    pipeline: gst::Element,
    frame_buffer: Arc<Mutex<FrameBuffer>>,
    is_audio_only: bool,
}

impl MediaEngine {
    fn new(path: &PathBuf) -> Result<Self, String> {
        let uri = gst::glib::filename_to_uri(path, None)
            .map_err(|e| format!("Error de URI: {}", e))?;

        let pipeline = gst::ElementFactory::make("playbin")
            .property("uri", &uri)
            .build()
            .map_err(|e| format!("No se pudo crear playbin: {}", e))?;

        let frame_buffer = Arc::new(Mutex::new(FrameBuffer {
            pixels: Vec::new(),
            width: 0,
            height: 0,
            dirty: false,
        }));

        // Configurar Video Sink de baja latencia directo a memoria compartida
        let appsink = gst_app::AppSink::builder()
            .caps(
                &gst_video::VideoCapsBuilder::new()
                    .format(gst_video::VideoFormat::Rgba)
                    .build(),
            )
            .drop(true)
            .max_buffers(1) // Evita acumulación de RAM (Zero-buffering overhead)
            .build();

        let fb_clone = Arc::clone(&frame_buffer);
        appsink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                    let caps = sample.caps().ok_or(gst::FlowError::Error)?;
                    let info = gst_video::VideoInfo::from_caps(caps)
                        .map_err(|_| gst::FlowError::Error)?;

                    let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                    if let Ok(mut fb) = fb_clone.lock() {
                        fb.width = info.width() as usize;
                        fb.height = info.height() as usize;
                        fb.pixels.clear();
                        fb.pixels.extend_from_slice(map.as_slice());
                        fb.dirty = true;
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );

        pipeline.set_property("video-sink", &appsink);
        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| format!("Error al iniciar reproducción: {}", e))?;

        // Detectar si el archivo es solo audio
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        let is_audio_only = matches!(ext.as_str(), "mp3" | "flac" | "wav" | "ogg" | "m4a" | "opus" | "aac");

        Ok(Self {
            pipeline,
            frame_buffer,
            is_audio_only,
        })
    }

    fn toggle_play_pause(&self) {
        let (_, current, _) = self.pipeline.state(gst::ClockTime::from_mseconds(10));
        let next = if current == gst::State::Playing {
            gst::State::Paused
        } else {
            gst::State::Playing
        };
        let _ = self.pipeline.set_state(next);
    }

    fn is_playing(&self) -> bool {
        let (_, current, _) = self.pipeline.state(gst::ClockTime::from_mseconds(5));
        current == gst::State::Playing
    }

    fn position(&self) -> f64 {
        self.pipeline
            .query_position::<gst::ClockTime>()
            .map(|p| p.seconds_f64())
            .unwrap_or(0.0)
    }

    fn duration(&self) -> f64 {
        self.pipeline
            .query_duration::<gst::ClockTime>()
            .map(|d| d.seconds_f64())
            .unwrap_or(0.0)
    }

    fn seek(&self, seconds: f64) {
        let pos = gst::ClockTime::from_seconds_f64(seconds.max(0.0));
        let _ = self.pipeline.seek_simple(
            gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT,
            pos,
        );
    }

    fn set_volume(&self, vol: f64) {
        self.pipeline.set_property("volume", vol.clamp(0.0, 1.5));
    }

    fn set_mute(&self, mute: bool) {
        self.pipeline.set_property("mute", mute);
    }
}

impl Drop for MediaEngine {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

struct TurboPlayerApp {
    engine: Option<MediaEngine>,
    texture: Option<egui::TextureHandle>,
    current_file: String,
    volume: f64,
    muted: bool,
    fullscreen: bool,
    error_msg: Option<String>,
}

impl Default for TurboPlayerApp {
    fn default() -> Self {
        Self {
            engine: None,
            texture: None,
            current_file: String::from("Ningún archivo cargado"),
            volume: 1.0,
            muted: false,
            fullscreen: false,
            error_msg: None,
        }
    }
}

impl TurboPlayerApp {
    fn open_file(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter(
                "Multimedia",
                &[
                    "mp4", "mkv", "webm", "avi", "mov", "mp3", "flac", "wav", "ogg", "m4a", "opus",
                ],
            )
            .pick_file()
        {
            self.load_path(path);
        }
    }

    fn load_path(&mut self, path: PathBuf) {
        self.error_msg = None;
        self.texture = None;
        match MediaEngine::new(&path) {
            Ok(engine) => {
                engine.set_volume(self.volume);
                engine.set_mute(self.muted);
                self.current_file = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Archivo")
                    .to_string();
                self.engine = Some(engine);
            }
            Err(e) => self.error_msg = Some(e),
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        ctx.input(|i| {
            // Abrir archivo: Ctrl + O
            if i.modifiers.ctrl && i.key_pressed(egui::Key::O) {
                self.open_file();
            }
            // Pantalla completa: F o F11
            if i.key_pressed(egui::Key::F) || i.key_pressed(egui::Key::F11) {
                self.fullscreen = !self.fullscreen;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
            }
            // Salir de pantalla completa: Escape
            if i.key_pressed(egui::Key::Escape) && self.fullscreen {
                self.fullscreen = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            }

            if let Some(engine) = &self.engine {
                // Play / Pausa: Espacio
                if i.key_pressed(egui::Key::Space) {
                    engine.toggle_play_pause();
                }
                // Adelantar / Retroceder 5s: Flechas Izquierda / Derecha
                if i.key_pressed(egui::Key::ArrowRight) {
                    let pos = engine.position();
                    engine.seek(pos + 5.0);
                }
                if i.key_pressed(egui::Key::ArrowLeft) {
                    let pos = engine.position();
                    engine.seek(pos - 5.0);
                }
                // Volumen: Flechas Arriba / Abajo
                if i.key_pressed(egui::Key::ArrowUp) {
                    self.volume = (self.volume + 0.05).min(1.5);
                    engine.set_volume(self.volume);
                }
                if i.key_pressed(egui::Key::ArrowDown) {
                    self.volume = (self.volume - 0.05).max(0.0);
                    engine.set_volume(self.volume);
                }
                // Silenciar: M
                if i.key_pressed(egui::Key::M) {
                    self.muted = !self.muted;
                    engine.set_mute(self.muted);
                }
            }
        });
    }
}

impl eframe::App for TurboPlayerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_shortcuts(ctx);

        // Soporte para arrastrar y soltar archivos (Drag & Drop)
        ctx.input(|i| {
            if let Some(file) = i.raw.dropped_files.first() {
                if let Some(path) = &file.path {
                    self.load_path(path.clone());
                }
            }
        });

        // Actualizar textura de video solo si hay un frame nuevo (ahorro de CPU/GPU)
        if let Some(engine) = &self.engine {
            if !engine.is_audio_only {
                if let Ok(mut fb) = engine.frame_buffer.lock() {
                    if fb.dirty && fb.width > 0 && fb.height > 0 {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            [fb.width, fb.height],
                            &fb.pixels,
                        );
                        match &mut self.texture {
                            Some(tex) => tex.set(image, egui::TextureOptions::LINEAR),
                            None => {
                                self.texture = Some(ctx.load_texture(
                                    "video_frame",
                                    image,
                                    egui::TextureOptions::LINEAR,
                                ));
                            }
                        }
                        fb.dirty = false;
                    }
                }
            }
            if engine.is_playing() {
                // Refresco sincronizado (~60fps) solo mientras se reproduce
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        }

        // Panel inferior: Controles minimalistas
        egui::TopBottomPanel::bottom("controls")
            .frame(egui::Frame::none().fill(egui::Color32::from_rgb(18, 18, 22)).inner_margin(10.0))
            .show(ctx, |ui| {
                ui.vertical(|ui| {
                    // Barra de progreso
                    if let Some(engine) = &self.engine {
                        let dur = engine.duration();
                        let mut pos = engine.position();

                        ui.horizontal(|ui| {
                            ui.label(format_time(pos));
                            let slider = egui::Slider::new(&mut pos, 0.0..=dur.max(0.1))
                                .show_value(false)
                                .trailing_fill(true);
                            if ui.add_sized([ui.available_width() - 55.0, 16.0], slider).changed() {
                                engine.seek(pos);
                            }
                            ui.label(format_time(dur));
                        });
                    }

                    ui.add_space(4.0);

                    // Botones de control
                    ui.horizontal(|ui| {
                        if ui.button("📂 Abrir").clicked() {
                            self.open_file();
                        }

                        if let Some(engine) = &self.engine {
                            if ui.button("⏪ -5s").clicked() {
                                engine.seek(engine.position() - 5.0);
                            }

                            let play_label = if engine.is_playing() { "⏸ Pausa" } else { "▶ Play" };
                            if ui.button(play_label).clicked() {
                                engine.toggle_play_pause();
                            }

                            if ui.button("⏩ +5s").clicked() {
                                engine.seek(engine.position() + 5.0);
                            }

                            ui.separator();

                            let mute_icon = if self.muted || self.volume == 0.0 { "🔇" } else { "🔊" };
                            if ui.button(mute_icon).clicked() {
                                self.muted = !self.muted;
                                engine.set_mute(self.muted);
                            }

                            let mut vol = self.volume;
                            if ui
                                .add(egui::Slider::new(&mut vol, 0.0..=1.5).show_value(false))
                                .changed()
                            {
                                self.volume = vol;
                                self.muted = false;
                                engine.set_mute(false);
                                engine.set_volume(vol);
                            }
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(if self.fullscreen { "🗗" } else { "⛶" }).clicked() {
                                self.fullscreen = !self.fullscreen;
                                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(
                                    self.fullscreen,
                                ));
                            }
                            ui.label(
                                egui::RichText::new(&self.current_file)
                                    .color(egui::Color32::GRAY)
                                    .small(),
                            );
                        });
                    });
                });
            });

        // Panel central: Renderizado de Video o Vista Minimalista de Audio
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(egui::Color32::BLACK))
            .show(ctx, |ui| {
                if let Some(err) = &self.error_msg {
                    ui.centered_and_justified(|ui| {
                        ui.colored_label(egui::Color32::RED, err);
                    });
                    return;
                }

                match (&self.engine, &self.texture) {
                    (Some(engine), Some(tex)) if !engine.is_audio_only => {
                        let available = ui.available_size();
                        let tex_size = tex.size_vec2();
                        let scale = (available.x / tex_size.x).min(available.y / tex_size.y);
                        let render_size = tex_size * scale;

                        ui.centered_and_justified(|ui| {
                            ui.image((tex.id(), render_size));
                        });
                    }
                    (Some(engine), _) if engine.is_audio_only => {
                        ui.centered_and_justified(|ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(ui.available_height() * 0.38);
                                ui.heading(
                                    egui::RichText::new("🎵 Reproduciendo Audio")
                                        .color(egui::Color32::LIGHT_GRAY),
                                );
                                ui.add_space(8.0);
                                ui.label(
                                    egui::RichText::new(&self.current_file)
                                        .color(egui::Color32::WHITE)
                                        .size(18.0),
                                );
                            });
                        });
                    }
                    _ => {
                        ui.centered_and_justified(|ui| {
                            ui.label(
                                egui::RichText::new(
                                    "Arrastra un archivo aquí o presiona Ctrl + O para abrir",
                                )
                                .color(egui::Color32::DARK_GRAY)
                                .size(16.0),
                            );
                        });
                    }
                }
            });
    }
}

fn format_time(seconds: f64) -> String {
    let total = seconds as u64;
    let mins = total / 60;
    let secs = total % 60;
    format!("{:02}:{:02}", mins, secs)
}

fn main() -> eframe::Result<()> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(root) = exe.parent() {
            let plugin_dir = root.join("plugins");
            if plugin_dir.is_dir() {
                std::env::set_var("GST_PLUGIN_PATH", &plugin_dir);
                std::env::set_var("GST_PLUGIN_SYSTEM_PATH", &plugin_dir);
            }

            let path = std::env::var_os("PATH").unwrap_or_else(|| OsString::new());
            let mut paths = vec![root.to_path_buf()];
            paths.extend(std::env::split_paths(&path));
            if let Ok(updated_path) = std::env::join_paths(paths) {
                std::env::set_var("PATH", updated_path);
            }
        }
    }

    gst::init().expect("Error al inicializar GStreamer");

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 580.0])
            .with_title("TurboPlayer"),
        vsync: true,
        ..Default::default()
    };

    eframe::run_native(
        "TurboPlayer",
        options,
        Box::new(|_cc| Ok(Box::<TurboPlayerApp>::default())),
    )
}