//! The asset viewer application: content browser, viewport, details, log.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Instant;

use eframe::egui::{self, Color32, RichText};

use crate::loaders::{self, PackageEntry, PackageListing};
use crate::scene::{Scene, ViewMesh};
use crate::theme;
use crate::viewport::Viewport;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LogLevel {
    Info,
    Ok,
    Warn,
    Error,
}

struct LogLine {
    at: f32,
    level: LogLevel,
    text: String,
}

struct DirEntry {
    path: PathBuf,
    name: String,
    is_dir: bool,
}

/// What was asked to load, so the result can be matched to the selection.
#[derive(Clone, PartialEq)]
struct LoadRequest {
    path: PathBuf,
    object: Option<PackageEntry>,
}

type LoadResult = (LoadRequest, anyhow::Result<ViewMesh>, f32);

pub struct ViewerApp {
    /// The scene shown in the viewport. Public so embedding tools can drive it.
    pub scene: Scene,
    pub viewport: Viewport,
    folder: PathBuf,
    folder_edit: String,
    entries: Vec<DirEntry>,
    filter: String,
    selected: Option<LoadRequest>,
    listings: HashMap<PathBuf, Result<PackageListing, String>>,
    expanded: Option<PathBuf>,
    loading: Option<LoadRequest>,
    tx: mpsc::Sender<LoadResult>,
    rx: mpsc::Receiver<LoadResult>,
    thumbnails: Vec<Option<egui::TextureHandle>>,
    thumbnails_for: Option<u64>,
    log: Vec<LogLine>,
    started: Instant,
}

impl ViewerApp {
    pub fn new(cc: &eframe::CreationContext<'_>, start: Option<PathBuf>) -> Self {
        theme::apply(&cc.egui_ctx);
        let (tx, rx) = mpsc::channel();
        let folder = match &start {
            Some(p) if p.is_dir() => p.clone(),
            Some(p) => p.parent().map(Path::to_path_buf).unwrap_or_default(),
            None => default_folder(),
        };
        let mut app = ViewerApp {
            scene: Scene::default(),
            viewport: Viewport::default(),
            folder_edit: folder.display().to_string(),
            folder: PathBuf::new(),
            entries: Vec::new(),
            filter: String::new(),
            selected: None,
            listings: HashMap::new(),
            expanded: None,
            loading: None,
            tx,
            rx,
            thumbnails: Vec::new(),
            thumbnails_for: None,
            log: Vec::new(),
            started: Instant::now(),
        };
        app.log(LogLevel::Info, "Unrealizer viewer ready".into());
        app.open_folder(folder);
        if let Some(p) = start.filter(|p| p.is_file()) {
            app.request_load(&cc.egui_ctx, p, None);
        }
        app
    }

    fn log(&mut self, level: LogLevel, text: String) {
        let at = self.started.elapsed().as_secs_f32();
        match level {
            LogLevel::Error => tracing::warn!("{text}"),
            _ => tracing::info!("{text}"),
        }
        self.log.push(LogLine { at, level, text });
    }

    fn open_folder(&mut self, folder: PathBuf) {
        match read_folder(&folder) {
            Ok(entries) => {
                self.entries = entries;
                self.folder_edit = folder.display().to_string();
                self.folder = folder;
                self.expanded = None;
            }
            Err(e) => self.log(LogLevel::Error, format!("{}: {e}", folder.display())),
        }
    }

    /// Load a file in the background; the viewport keeps running meanwhile.
    pub fn request_load(
        &mut self,
        ctx: &egui::Context,
        path: PathBuf,
        object: Option<PackageEntry>,
    ) {
        let request = LoadRequest { path, object };
        self.selected = Some(request.clone());
        self.loading = Some(request.clone());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let t = Instant::now();
            let result = loaders::load(&request.path, request.object.as_ref());
            let _ = tx.send((request, result, t.elapsed().as_secs_f32()));
            ctx.request_repaint();
        });
    }

    fn poll_loads(&mut self) {
        while let Ok((request, result, secs)) = self.rx.try_recv() {
            if self.loading.as_ref() == Some(&request) {
                self.loading = None;
            }
            let label = match &request.object {
                Some(o) => format!("{} › {}", file_name(&request.path), o.name),
                None => file_name(&request.path),
            };
            match result {
                Ok(mesh) => {
                    self.log(
                        LogLevel::Ok,
                        format!(
                            "Loaded {label}: {} verts, {} tris, {} bones ({:.0} ms)",
                            mesh.positions.len(),
                            mesh.triangle_count(),
                            mesh.bones.len(),
                            secs * 1000.0
                        ),
                    );
                    self.scene.set_single(mesh);
                }
                Err(e) => self.log(LogLevel::Error, format!("{label}: {e:#}")),
            }
        }
    }

    fn toggle_listing(&mut self, path: &Path) {
        if self.expanded.as_deref() == Some(path) {
            self.expanded = None;
            return;
        }
        self.expanded = Some(path.to_path_buf());
        if !self.listings.contains_key(path) {
            let listing = loaders::list_package(path).map_err(|e| format!("{e:#}"));
            if let Err(e) = &listing {
                self.log(LogLevel::Warn, format!("{}: {e}", file_name(path)));
            }
            self.listings.insert(path.to_path_buf(), listing);
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("menu")
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_DEEP)
                    .inner_margin(egui::Margin::symmetric(8, 4)),
            )
            .show(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    ui.label(
                        RichText::new("⚡ UNREALIZER")
                            .strong()
                            .color(theme::TEXT_BRIGHT),
                    );
                    ui.add_space(12.0);
                    ui.menu_button("File", |ui| {
                        if ui.button("Clear viewport").clicked() {
                            self.scene.clear();
                            self.selected = None;
                        }
                        if ui.button("Quit").clicked() {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    });
                    ui.menu_button("View", |ui| {
                        for mode in crate::render::ViewMode::ALL {
                            ui.radio_value(&mut self.viewport.options.mode, mode, mode.label());
                        }
                        ui.separator();
                        ui.checkbox(&mut self.viewport.options.show_grid, "Grid");
                        ui.checkbox(&mut self.viewport.options.show_bones, "Skeleton");
                    });
                    ui.menu_button("Help", |ui| {
                        ui.label("Unrealizer asset viewer");
                        ui.label(
                            RichText::new("UT99 · UT2004 · UC2 · UT3 · UE4 · UE5")
                                .color(theme::TEXT_DIM),
                        );
                    });
                });
            });
    }

    fn content_browser(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::left("content_browser")
            .resizable(true)
            .default_size(300.0)
            .min_size(220.0)
            .frame(theme::panel_frame())
            .show(ui, |ui| {
                theme::panel_header(ui, "🗁", "Content Browser");
                egui::Frame::new()
                    .inner_margin(egui::Margin::same(6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button("⬆").on_hover_text("Parent folder").clicked() {
                                if let Some(parent) = self.folder.parent() {
                                    self.open_folder(parent.to_path_buf());
                                }
                            }
                            let edit = ui.add(
                                egui::TextEdit::singleline(&mut self.folder_edit)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("Folder path"),
                            );
                            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                self.open_folder(PathBuf::from(self.folder_edit.trim()));
                            }
                        });
                        ui.add(
                            egui::TextEdit::singleline(&mut self.filter)
                                .desired_width(f32::INFINITY)
                                .hint_text("🔍 Search assets"),
                        );
                    });
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.browser_entries(ui, &ctx));
            });
    }

    fn browser_entries(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let filter = self.filter.to_ascii_lowercase();
        let mut open_dir = None;
        let mut toggle = None;
        let mut load = None;
        for entry in &self.entries {
            if !filter.is_empty() && !entry.name.to_ascii_lowercase().contains(&filter) {
                continue;
            }
            if entry.is_dir {
                let r = ui.selectable_label(false, format!("📁 {}", entry.name));
                if r.double_clicked() || r.clicked() {
                    open_dir = Some(entry.path.clone());
                }
                continue;
            }
            let family = loaders::guess_family(&entry.path);
            let is_package = !matches!(
                entry
                    .path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
                Some("gltf" | "glb" | "3d")
            );
            let selected = self
                .selected
                .as_ref()
                .is_some_and(|s| s.path == entry.path && s.object.is_none());
            let expanded = self.expanded.as_deref() == Some(entry.path.as_path());
            ui.horizontal(|ui| {
                if is_package {
                    let arrow = if expanded { "⏷" } else { "⏵" };
                    if ui
                        .small_button(arrow)
                        .on_hover_text("Show meshes inside")
                        .clicked()
                    {
                        toggle = Some(entry.path.clone());
                    }
                } else {
                    ui.add_space(22.0);
                }
                let loading = self.loading.as_ref().is_some_and(|l| l.path == entry.path);
                let text = if loading {
                    format!("⏳ {}", entry.name)
                } else {
                    format!("📄 {}", entry.name)
                };
                let r = ui.selectable_label(selected, text);
                if r.clicked() {
                    load = Some((entry.path.clone(), None));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    theme::badge(ui, family, theme::family_color(family));
                });
            });
            if expanded {
                match self.listings.get(&entry.path) {
                    Some(Ok(listing)) => {
                        ui.indent(entry.path.display().to_string(), |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} · {} exports",
                                    listing.generation, listing.export_count
                                ))
                                .size(11.0)
                                .color(theme::TEXT_DIM),
                            );
                            if listing.viewable.is_empty() {
                                ui.label(
                                    RichText::new("No mesh exports")
                                        .size(11.0)
                                        .color(theme::TEXT_DIM),
                                );
                            }
                            for obj in &listing.viewable {
                                let sel = self.selected.as_ref().is_some_and(|s| {
                                    s.path == entry.path && s.object.as_ref() == Some(obj)
                                });
                                let icon = if obj.class.eq_ignore_ascii_case("StaticMesh") {
                                    "◼"
                                } else {
                                    "🏃"
                                };
                                let r = ui
                                    .selectable_label(sel, format!("{icon} {}", obj.name))
                                    .on_hover_text(&obj.class);
                                if r.clicked() {
                                    load = Some((entry.path.clone(), Some(obj.clone())));
                                }
                            }
                        });
                    }
                    Some(Err(e)) => {
                        ui.label(RichText::new(e).size(11.0).color(theme::ERROR));
                    }
                    None => {}
                }
            }
        }
        if let Some(dir) = open_dir {
            self.open_folder(dir);
        }
        if let Some(path) = toggle {
            self.toggle_listing(&path);
        }
        if let Some((path, obj)) = load {
            self.request_load(ctx, path, obj);
        }
    }

    fn refresh_thumbnails(&mut self, ctx: &egui::Context) {
        if self.thumbnails_for == Some(self.scene.revision()) {
            return;
        }
        self.thumbnails_for = Some(self.scene.revision());
        self.thumbnails = self
            .scene
            .models()
            .first()
            .map(|m| {
                m.mesh
                    .materials
                    .iter()
                    .map(|mat| {
                        let img = mat.texture.as_ref()?;
                        let pixels_ok = img.pixels.len() == (img.width * img.height * 4) as usize;
                        pixels_ok.then(|| {
                            ctx.load_texture(
                                &img.name,
                                egui::ColorImage::from_rgba_unmultiplied(
                                    [img.width as usize, img.height as usize],
                                    &img.pixels,
                                ),
                                egui::TextureOptions::LINEAR,
                            )
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
    }

    fn details(&mut self, ui: &mut egui::Ui) {
        self.refresh_thumbnails(&ui.ctx().clone());
        egui::Panel::right("details")
            .resizable(true)
            .default_size(300.0)
            .min_size(240.0)
            .frame(theme::panel_frame())
            .show(ui, |ui| {
                theme::panel_header(ui, "☰", "Details");
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Frame::new()
                            .inner_margin(egui::Margin::same(8))
                            .show(ui, |ui| self.details_body(ui));
                    });
            });
    }

    fn details_body(&mut self, ui: &mut egui::Ui) {
        let Some(model) = self.scene.models().first() else {
            ui.label(RichText::new("Nothing selected").color(theme::TEXT_DIM));
            return;
        };
        let mesh = model.mesh.clone();
        ui.label(
            RichText::new(&mesh.name)
                .size(17.0)
                .strong()
                .color(theme::TEXT_BRIGHT),
        );
        ui.horizontal(|ui| {
            theme::badge(ui, mesh.kind.label(), theme::ACCENT_WARM);
            ui.label(
                RichText::new(&mesh.source)
                    .color(theme::TEXT_DIM)
                    .size(11.0),
            );
        });
        ui.add_space(6.0);

        egui::CollapsingHeader::new("Mesh")
            .default_open(true)
            .show(ui, |ui| {
                egui::Grid::new("stats")
                    .num_columns(2)
                    .striped(true)
                    .show(ui, |ui| {
                        let mut row = |k: &str, v: String| {
                            ui.label(RichText::new(k).color(theme::TEXT_DIM));
                            ui.label(v);
                            ui.end_row();
                        };
                        row("Vertices", mesh.positions.len().to_string());
                        row("Triangles", mesh.triangle_count().to_string());
                        row("Sections", mesh.sections.len().to_string());
                        row("Materials", mesh.materials.len().to_string());
                        row("Bones", mesh.bones.len().to_string());
                        row("Animations", mesh.animation_names.len().to_string());
                        if mesh.morph_target_count > 0 {
                            row("Morph frames", mesh.morph_target_count.to_string());
                        }
                        if let Some((lo, hi)) = mesh.bounds() {
                            let s = hi - lo;
                            row(
                                "Bounds (uu)",
                                format!("{:.0} × {:.0} × {:.0}", s.x, s.y, s.z),
                            );
                        }
                    });
            });

        egui::CollapsingHeader::new(format!("Materials ({})", mesh.materials.len()))
            .default_open(true)
            .show(ui, |ui| {
                for (i, mat) in mesh.materials.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let size = egui::vec2(36.0, 36.0);
                        match self.thumbnails.get(i).and_then(|t| t.as_ref()) {
                            Some(tex) => {
                                ui.add(egui::Image::new((tex.id(), size)).corner_radius(2));
                            }
                            None => {
                                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                                let c = mat.base_color;
                                ui.painter().rect_filled(
                                    rect,
                                    2.0,
                                    Color32::from_rgb(
                                        (c[0] * 255.0) as u8,
                                        (c[1] * 255.0) as u8,
                                        (c[2] * 255.0) as u8,
                                    ),
                                );
                            }
                        }
                        ui.vertical(|ui| {
                            ui.label(RichText::new(&mat.name).color(theme::TEXT_BRIGHT));
                            let detail = match &mat.texture {
                                Some(t) => format!("Slot {i} · {}×{}", t.width, t.height),
                                None => format!("Slot {i} · no texture"),
                            };
                            ui.label(RichText::new(detail).size(11.0).color(theme::TEXT_DIM));
                        });
                    });
                }
            });

        if !mesh.bones.is_empty() {
            egui::CollapsingHeader::new(format!("Skeleton ({})", mesh.bones.len()))
                .default_open(false)
                .show(ui, |ui| {
                    let mut children: Vec<Vec<usize>> = vec![Vec::new(); mesh.bones.len()];
                    let mut roots = Vec::new();
                    for (i, b) in mesh.bones.iter().enumerate() {
                        match b.parent {
                            Some(p) if p < mesh.bones.len() && p != i => children[p].push(i),
                            _ => roots.push(i),
                        }
                    }
                    let mut stack: Vec<(usize, usize)> =
                        roots.into_iter().rev().map(|r| (r, 0)).collect();
                    let mut shown = 0;
                    while let Some((i, depth)) = stack.pop() {
                        shown += 1;
                        if shown > 2000 || depth > 256 {
                            break;
                        }
                        ui.horizontal(|ui| {
                            ui.add_space(depth as f32 * 10.0);
                            ui.label(RichText::new(format!("• {}", mesh.bones[i].name)).size(12.0));
                        });
                        for &c in children[i].iter().rev() {
                            stack.push((c, depth + 1));
                        }
                    }
                });
        }

        if !mesh.animation_names.is_empty() {
            egui::CollapsingHeader::new(format!("Animations ({})", mesh.animation_names.len()))
                .default_open(false)
                .show(ui, |ui| {
                    for name in &mesh.animation_names {
                        ui.label(RichText::new(format!("▶ {name}")).size(12.0));
                    }
                });
        }
    }

    fn output_log(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("output_log")
            .resizable(true)
            .default_size(120.0)
            .min_size(60.0)
            .frame(theme::panel_frame())
            .show(ui, |ui| {
                theme::panel_header(ui, "📋", "Output Log");
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(8, 4))
                            .show(ui, |ui| {
                                for line in &self.log {
                                    let (tag, color) = match line.level {
                                        LogLevel::Info => ("Log", theme::TEXT),
                                        LogLevel::Ok => ("Log", theme::OK),
                                        LogLevel::Warn => ("Warning", theme::WARN),
                                        LogLevel::Error => ("Error", theme::ERROR),
                                    };
                                    ui.label(
                                        RichText::new(format!(
                                            "[{:>7.2}] LogUnrealizer: {tag}: {}",
                                            line.at, line.text
                                        ))
                                        .monospace()
                                        .size(11.5)
                                        .color(color),
                                    );
                                }
                            });
                    });
            });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status")
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_DEEP)
                    .inner_margin(egui::Margin::symmetric(8, 3)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let text = match &self.loading {
                        Some(l) => format!("Loading {}…", file_name(&l.path)),
                        None => format!("{} asset(s) in scene", self.scene.models().len()),
                    };
                    ui.label(RichText::new(text).size(11.0).color(theme::TEXT_DIM));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("Unrealizer {}", env!("CARGO_PKG_VERSION")))
                                .size(11.0)
                                .color(theme::TEXT_DIM),
                        );
                    });
                });
            });
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        for path in dropped {
            if path.is_dir() {
                self.open_folder(path);
            } else {
                if let Some(parent) = path.parent() {
                    self.open_folder(parent.to_path_buf());
                }
                self.request_load(ctx, path, None);
            }
        }
    }
}

impl eframe::App for ViewerApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_loads();
        self.handle_dropped_files(&ctx);

        self.menu_bar(ui);
        self.status_bar(ui);
        self.content_browser(ui);
        self.details(ui);
        self.output_log(ui);

        egui::CentralPanel::no_frame()
            .frame(egui::Frame::new().fill(theme::BG_DEEP))
            .show(ui, |ui| {
                theme::header_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.viewport.toolbar(ui, &self.scene);
                });
                self.viewport.ui(ui, frame, &self.scene);
            });
        // Keep the viewport live while a load runs in the background.
        if self.loading.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn default_folder() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_default();
    let assets = cwd.join("test-assets");
    if assets.is_dir() {
        assets
    } else {
        cwd
    }
}

fn read_folder(folder: &Path) -> std::io::Result<Vec<DirEntry>> {
    let mut entries: Vec<DirEntry> = std::fs::read_dir(folder)?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let is_dir = path.is_dir();
            let ext = path
                .extension()
                .and_then(|x| x.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            // Show only the *_d.3d half of UE1 vertex-mesh pairs.
            let browsable = loaders::BROWSABLE_EXTENSIONS.contains(&ext.as_str())
                && !(ext == "3d" && name.to_ascii_lowercase().ends_with("_a.3d"));
            (is_dir || browsable).then_some(DirEntry { path, name, is_dir })
        })
        .collect();
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });
    Ok(entries)
}
