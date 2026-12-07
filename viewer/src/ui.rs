//! Toggleable egui 0.31 HUD and interactive Inspector panel.

use crate::cache::Cache;
use std::time::Instant;
use winit::event::WindowEvent;
use winit::window::Window;

pub fn logo_image() -> image::RgbaImage {
    image::load_from_memory(include_bytes!("../assets/icon.png")).expect("valid Dürer PNG").into_rgba8()
}

pub struct Ui {
    pub ctx: egui::Context,
    pub state: egui_winit::State,
    pub renderer: egui_wgpu::Renderer,
    copied_at: Option<Instant>,
    logo: egui::TextureHandle,
}

pub struct UiModel<'a> {
    pub fps: f32,
    pub dt_ms: f32,
    pub p50_ms: f32,
    pub p99_ms: f32,
    pub gpu_ms: f32,
    pub draws: u32,
    pub triangles: u64,
    pub splats: u64,
    pub resident_mb: f32,
    pub mem_budget_mb: u64,
    pub pending: u32,
    pub sun_elev: &'a mut f32,
    pub sun_azim: &'a mut f32,
    pub exposure: &'a mut f32,
    pub px_threshold: &'a mut f32,
    pub fade_duration: &'a mut f32,
    pub fx_shadows: &'a mut bool,
    pub fx_ao: &'a mut bool,
    pub fx_bloom: &'a mut bool,
    pub fx_pbr: &'a mut bool,
    pub fx_splats: &'a mut bool,
    pub lod_tint: &'a mut bool,
    pub vsync: &'a mut bool,
    pub inspector_open: &'a mut bool,
    pub cam_pos: [f32; 3],
    pub cam_yaw_deg: f32,
    pub cam_pitch_deg: f32,
    pub cam_speed: f32,
    pub has_pbr_atlas: bool,
    pub cache: &'a Cache,
}

#[derive(Default)]
pub struct UiActions {
    pub vsync_changed: bool,
    pub resume_flight: bool,
}

pub struct PreparedUi {
    pub paint_jobs: Vec<egui::ClippedPrimitive>,
    pub textures_delta: egui::TexturesDelta,
    pub screen: egui_wgpu::ScreenDescriptor,
}

impl Ui {
    pub fn new(window: &Window, device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let ctx = egui::Context::default();
        let state =
            egui_winit::State::new(ctx.clone(), egui::ViewportId::ROOT, window, Some(window.scale_factor() as f32), None, Some(device.limits().max_texture_dimension_2d as usize));
        let renderer = egui_wgpu::Renderer::new(device, format, None, 1, false);
        let logo = logo_image();
        let image = egui::ColorImage::from_rgba_unmultiplied([logo.width() as usize, logo.height() as usize], logo.as_raw());
        let logo = ctx.load_texture("Dürer logo", image, egui::TextureOptions::LINEAR);
        Self { ctx, state, renderer, copied_at: None, logo }
    }

    pub fn on_window_event(&mut self, window: &Window, event: &WindowEvent) -> egui_winit::EventResponse {
        self.state.on_window_event(window, event)
    }

    pub fn wants_pointer(&self) -> bool {
        self.ctx.wants_pointer_input() || self.ctx.is_pointer_over_area()
    }

    pub fn wants_keyboard(&self) -> bool {
        self.ctx.wants_keyboard_input()
    }

    pub fn prepare(&mut self, window: &Window, width: u32, height: u32, model: &mut UiModel<'_>) -> (PreparedUi, UiActions) {
        let raw_input = self.state.take_egui_input(window);
        let mut actions = UiActions::default();
        let prev_vsync = *model.vsync;

        let full_output = self.ctx.run(raw_input, |ctx| {
            // Compact HUD status pill when Inspector is closed
            if !*model.inspector_open {
                egui::Area::new(egui::Id::new("hud_pill")).anchor(egui::Align2::LEFT_TOP, [10.0, 10.0]).interactable(false).show(ctx, |ui| {
                    egui::Frame::new().fill(egui::Color32::from_black_alpha(150)).corner_radius(6.0).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "{:.0} FPS ({:.1} ms | GPU {:.1} ms)  |  {:.0} MB  |  Tab: Inspector  F1: Hide HUD",
                                model.fps, model.dt_ms, model.gpu_ms, model.resident_mb
                            ))
                            .color(egui::Color32::from_gray(235))
                            .size(12.5),
                        );
                    });
                });
                return;
            }

            let mut open = *model.inspector_open;
            egui::Window::new("Dürer Inspector").open(&mut open).default_pos([12.0, 12.0]).default_width(340.0).resizable(true).show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.image((self.logo.id(), egui::Vec2::splat(22.0)));
                    if ui.button("Resume Flight (Tab)").clicked() {
                        actions.resume_flight = true;
                    }
                    ui.label(egui::RichText::new("F1: Hide HUD").weak().small());
                });
                ui.separator();

                // Live telemetry
                egui::CollapsingHeader::new("Telemetry").default_open(true).show(ui, |ui| {
                    egui::Grid::new("telemetry_grid").num_columns(2).spacing([16.0, 3.0]).show(ui, |ui| {
                        ui.label("FPS / Frame");
                        ui.monospace(format!("{:.1} fps  ({:.2} ms)", model.fps, model.dt_ms));
                        ui.end_row();

                        ui.label("Frame p50 / p99");
                        ui.monospace(format!("{:.2} / {:.2} ms", model.p50_ms, model.p99_ms));
                        ui.end_row();

                        ui.label("GPU time");
                        ui.monospace(format!("{:.2} ms", model.gpu_ms));
                        ui.end_row();

                        ui.label("Draw calls");
                        ui.monospace(format!("{}", model.draws));
                        ui.end_row();

                        ui.label("Triangles");
                        ui.monospace(format!("{:.2} M ({})", model.triangles as f64 / 1e6, model.triangles));
                        ui.end_row();

                        ui.label("Splats");
                        ui.monospace(format!("{:.2} M ({})", model.splats as f64 / 1e6, model.splats));
                        ui.end_row();

                        ui.label("Resident GPU");
                        ui.monospace(format!("{:.1} / {} MB", model.resident_mb, model.mem_budget_mb));
                        ui.end_row();

                        ui.label("Pending loads");
                        ui.monospace(format!("{}", model.pending));
                        ui.end_row();
                    });
                });

                // Lighting & LOD sliders
                egui::CollapsingHeader::new("Lighting & LOD").default_open(true).show(ui, |ui| {
                    ui.add(egui::Slider::new(model.sun_elev, 5.0..=90.0).text("Sun Elevation (°)"));
                    ui.add(egui::Slider::new(model.sun_azim, 0.0..=360.0).text("Sun Azimuth (°)"));
                    ui.add(egui::Slider::new(model.exposure, 0.1..=3.0).text("Exposure"));
                    ui.add(egui::Slider::new(model.px_threshold, 1.0..=32.0).text("LOD Px Threshold"));
                    ui.add(egui::Slider::new(model.fade_duration, 0.0..=2.0).text("LOD Fade (s)"));
                });

                // Feature toggles
                egui::CollapsingHeader::new("Features").default_open(true).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(model.fx_shadows, "Shadows (F4)");
                        ui.checkbox(model.fx_ao, "SSAO (F6)");
                        ui.checkbox(model.fx_bloom, "Bloom (F7)");
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(model.fx_pbr, "LabPBR (F8)");
                        ui.checkbox(model.fx_splats, "Splats");
                        ui.checkbox(model.lod_tint, "LOD Tint (F3)");
                        ui.checkbox(model.vsync, "VSync (V)");
                    });
                });

                // Camera
                egui::CollapsingHeader::new("Camera").default_open(true).show(ui, |ui| {
                    ui.monospace(format!(
                        "pos: ({:.1}, {:.1}, {:.1})\nyaw: {:.1}°  pitch: {:.1}°  speed: {:.1}",
                        model.cam_pos[0], model.cam_pos[1], model.cam_pos[2], model.cam_yaw_deg, model.cam_pitch_deg, model.cam_speed
                    ));
                    ui.horizontal(|ui| {
                        if ui.button("Copy --pos/--look").clicked() {
                            let cmd =
                                format!("--pos {:.1},{:.1},{:.1} --look {:.1},{:.1}", model.cam_pos[0], model.cam_pos[1], model.cam_pos[2], model.cam_yaw_deg, model.cam_pitch_deg);
                            ctx.copy_text(cmd);
                            self.copied_at = Some(Instant::now());
                        }
                        if self.copied_at.is_some_and(|t| t.elapsed().as_secs_f32() < 2.0) {
                            ui.label(egui::RichText::new("Copied!").color(egui::Color32::LIGHT_GREEN));
                        }
                    });
                });

                // Cache metadata from manifest.json
                egui::CollapsingHeader::new("Cache Metadata").default_open(false).show(ui, |ui| {
                    egui::Grid::new("cache_meta_grid").num_columns(2).spacing([12.0, 3.0]).show(ui, |ui| {
                        ui.label("Cache dir");
                        ui.monospace(model.cache.dir.display().to_string());
                        ui.end_row();

                        ui.label("Manifest version");
                        ui.monospace(format!("v{}", model.cache.version));
                        ui.end_row();

                        ui.label("PBR atlas");
                        let pbr_label = match &model.cache.pbr_atlas {
                            Some(name) if model.has_pbr_atlas => format!("{name} (loaded)"),
                            Some(name) => format!("{name} (missing)"),
                            None if model.has_pbr_atlas => "atlas_pbr.bin (loaded)".to_string(),
                            None => "none (neutral fallback)".to_string(),
                        };
                        ui.monospace(pbr_label);
                        ui.end_row();

                        if let Some(p) = &model.cache.pipeline {
                            ui.label("Producer");
                            ui.monospace(format!("{} {}", p.producer, p.producer_version));
                            ui.end_row();

                            ui.label("MC / Source");
                            ui.monospace(format!("{} ({})", p.mc_version, p.source_kind));
                            ui.end_row();
                        }

                        ui.label("Nodes / Max LOD");
                        ui.monospace(format!("{} / L{}", model.cache.nodes.len(), model.cache.max_level));
                        ui.end_row();

                        ui.label("Materials");
                        ui.monospace(format!("{}", model.cache.materials.len()));
                        ui.end_row();
                    });
                    if !model.cache.info.is_empty() {
                        ui.label(egui::RichText::new(&model.cache.info).small().weak());
                    }
                });
            });
            *model.inspector_open = open;
            if actions.resume_flight {
                *model.inspector_open = false;
            }
        });

        actions.vsync_changed = *model.vsync != prev_vsync;
        self.state.handle_platform_output(window, full_output.platform_output);
        let paint_jobs = self.ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [width.max(1), height.max(1)], pixels_per_point: full_output.pixels_per_point };
        (PreparedUi { paint_jobs, textures_delta: full_output.textures_delta, screen }, actions)
    }

    pub fn upload_and_render(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, prep: PreparedUi) {
        for (id, delta) in &prep.textures_delta.set {
            self.renderer.update_texture(device, queue, *id, delta);
        }
        let extra = self.renderer.update_buffers(device, queue, enc, &prep.paint_jobs, &prep.screen);
        if !extra.is_empty() {
            queue.submit(extra);
        }
        {
            let rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            let mut rp = rp.forget_lifetime();
            self.renderer.render(&mut rp, &prep.paint_jobs, &prep.screen);
        }
        for id in &prep.textures_delta.free {
            self.renderer.free_texture(id);
        }
    }
}
