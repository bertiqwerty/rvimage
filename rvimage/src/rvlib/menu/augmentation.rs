use std::{collections::HashMap, mem, time::Duration};

use egui::{
    Color32, ColorImage, Rect, Sense, Shape, Stroke, TextureHandle, TextureOptions, Ui, pos2, vec2,
};
use rvimage_domain::{Canvas, GeoFig, RvError, RvResult, rverr};

use crate::{
    augmentation::{AugmentationClient, AugmentationResult},
    control::Control,
    menu::{
        params_menu::{BOOL_LABEL, FLOAT_LABEL, INT_LABEL, TEXT_LABEL},
        ui_util::{process_number, text_edit_singleline, update_numeric_attribute},
    },
    parameters::{CATEGORY_SEPARATOR, CategorizedParamMap, ParamMapUntagged, ParamVal},
    tools_data::annotations::InstanceAnnotations,
    world::DataRaw,
};

const BRUSH_OVERLAY_ALPHA: u8 = 128;
const BBOX_OVERLAY_THICKNESS: f32 = 2.0;
const RESULT_MAX_HEIGHT: f32 = 800.0;

/// Values of the parameters with a collapsible section per sub-category. Parameters cannot be
/// added, removed, or renamed since they are defined by the server. `key` identifies the
/// value buffers of this level.
fn param_values_menu(
    ui: &mut Ui,
    params: CategorizedParamMap,
    key: &str,
    value_buffers: &mut HashMap<String, String>,
    are_tools_active: &mut bool,
) -> CategorizedParamMap {
    let (mut level_params, categories) = params.into_parts();
    egui::Grid::new(("augmentation_params", key))
        .num_columns(2)
        .show(ui, |ui| {
            for (name, val) in level_params.iter_mut() {
                ui.label(name);
                let buffer = value_buffers
                    .entry(format!("{key}{CATEGORY_SEPARATOR}{name}"))
                    .or_insert_with(|| val.to_string());
                match val {
                    ParamVal::Bool(b) => {
                        ui.checkbox(b, "").on_hover_text(BOOL_LABEL);
                    }
                    ParamVal::Float(x) => {
                        update_numeric_attribute(ui, are_tools_active, x, FLOAT_LABEL, buffer);
                    }
                    ParamVal::Int(x) => {
                        update_numeric_attribute(ui, are_tools_active, x, INT_LABEL, buffer);
                    }
                    ParamVal::Str(s) => {
                        text_edit_singleline(ui, s, are_tools_active).on_hover_text(TEXT_LABEL);
                    }
                }
                ui.end_row();
            }
        });
    let categories = categories
        .into_iter()
        .map(|(name, category)| {
            let sub_key = format!("{key}{CATEGORY_SEPARATOR}{name}");
            let mut category = Some(category);
            egui::CollapsingHeader::new(&name)
                .id_salt(("augmentation_param_category", &sub_key))
                .default_open(true)
                .show(ui, |ui| {
                    category = category.take().map(|c| {
                        param_values_menu(ui, c, &sub_key, value_buffers, are_tools_active)
                    });
                });
            (name, category.unwrap_or_default())
        })
        .collect();
    CategorizedParamMap::from_parts(level_params, categories)
}

fn rgb_2_clr(rgb: Option<&[u8; 3]>, alpha: u8) -> Color32 {
    let [r, g, b] = rgb.copied().unwrap_or([255, 255, 255]);
    Color32::from_rgba_unmultiplied(r, g, b, alpha)
}

/// Transparent image with the brush annotations in the colors of their labels.
fn brush_overlay(
    annos: &InstanceAnnotations<Canvas>,
    colors: &[[u8; 3]],
    w: usize,
    h: usize,
) -> ColorImage {
    let mut overlay = ColorImage::filled([w, h], Color32::TRANSPARENT);
    for (canvas, cat_idx, _) in annos.iter() {
        let clr = rgb_2_clr(colors.get(cat_idx), BRUSH_OVERLAY_ALPHA);
        let (bb_x, bb_y, bb_w) = (
            canvas.bb.x as usize,
            canvas.bb.y as usize,
            canvas.bb.w as usize,
        );
        for (i, _) in canvas.mask.iter().enumerate().filter(|(_, m)| **m > 0) {
            let (x, y) = (bb_x + i % bb_w.max(1), bb_y + i / bb_w.max(1));
            if x < w
                && let Some(pixel) = overlay.pixels_mut().get_mut(y * w + x)
            {
                *pixel = clr;
            }
        }
    }
    overlay
}

struct ResultView {
    texture: TextureHandle,
    brush_texture: Option<TextureHandle>,
    bbox: Option<(InstanceAnnotations<GeoFig>, Vec<[u8; 3]>)>,
    attributes: Option<ParamMapUntagged>,
    msg: Option<String>,
    seed: u64,
    file_label: String,
}
impl ResultView {
    fn new(ctx: &egui::Context, res: AugmentationResult) -> Self {
        let rgba = res.image.to_rgba8();
        let (w, h) = (rgba.width() as usize, rgba.height() as usize);
        let image = ColorImage::from_rgba_unmultiplied([w, h], rgba.as_raw());
        let texture = ctx.load_texture("augmented", image, TextureOptions::LINEAR);
        let brush_texture = res.brush.map(|(annos, colors)| {
            ctx.load_texture(
                "augmented_brush",
                brush_overlay(&annos, &colors, w, h),
                TextureOptions::NEAREST,
            )
        });
        Self {
            texture,
            brush_texture,
            bbox: res.bbox,
            attributes: res.attributes,
            msg: res.msg,
            seed: res.seed,
            file_label: res.file_label,
        }
    }
    fn show_image(&self, ui: &mut Ui, overlay: bool) {
        let [w, h] = self.texture.resolution().map(|s| s as f32);
        let scale = (ui.available_width() / w).min(RESULT_MAX_HEIGHT / h);
        let (rect, _) = ui.allocate_exact_size(vec2(w * scale, h * scale), Sense::hover());
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let painter = ui.painter_at(rect);
        painter.image(self.texture.id(), rect, uv, Color32::WHITE);
        if !overlay {
            return;
        }
        if let Some(brush_texture) = &self.brush_texture {
            painter.image(brush_texture.id(), rect, uv, Color32::WHITE);
        }
        if let Some((annos, colors)) = &self.bbox {
            let to_screen = |x: f64, y: f64| rect.min + vec2(x as f32 * scale, y as f32 * scale);
            for (geo, cat_idx, _) in annos.iter() {
                let points = match geo {
                    GeoFig::BB(bb) => bb.points_iter().map(|p| to_screen(p.x, p.y)).collect(),
                    GeoFig::Poly(poly) => poly.points_iter().map(|p| to_screen(p.x, p.y)).collect(),
                };
                let stroke =
                    Stroke::new(BBOX_OVERLAY_THICKNESS, rgb_2_clr(colors.get(cat_idx), 255));
                painter.add(Shape::closed_line(points, stroke));
            }
        }
    }
}

/// Window to define the augmentation pipeline and window to show the augmented image.
#[derive(Default)]
pub struct AugmentationMenu {
    pub show: bool,
    show_result: bool,
    overlay: bool,
    client: AugmentationClient,
    result: Option<ResultView>,
    // step name and parameter path -> text of the value input field
    param_value_buffers: HashMap<String, HashMap<String, String>>,
    seed_buffer: String,
    timeout_buffer: String,
}

impl AugmentationMenu {
    pub fn new() -> Self {
        Self {
            overlay: true,
            ..Default::default()
        }
    }
    /// Input fields show the stored values again, e.g., after a project has been loaded.
    pub fn reset_buffers(&mut self) {
        self.param_value_buffers.clear();
        self.seed_buffer.clear();
        self.timeout_buffer.clear();
    }
    fn check_responses(&mut self, ctx: &egui::Context, ctrl: &mut Control) -> RvResult<()> {
        if let Some(offered) = self.client.check_offered() {
            let offered = offered?;
            tracing::info!("received {} augmentations", offered.len());
            ctrl.data.augmentation.update_from_server(offered);
            self.reset_buffers();
        }
        if let Some(res) = self.client.check_result() {
            self.result = Some(ResultView::new(ctx, res?));
            self.show_result = true;
        }
        if self.client.is_loading_offered() || self.client.is_augmenting() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        Ok(())
    }

    fn augment(&mut self, ctrl: &Control, data_raw: &DataRaw) -> RvResult<()> {
        if ctrl.flags().is_loading_screen_active {
            return Err(rverr!("wait until the image is loaded"));
        }
        self.client.augment(
            &ctrl.cfg.prj.augmentation,
            data_raw,
            &ctrl.data.augmentation,
        )
    }

    fn pipeline_ui(
        &mut self,
        ui: &mut Ui,
        ctrl: &mut Control,
        data_raw: &DataRaw,
        are_tools_active: &mut bool,
    ) -> RvResult<()> {
        let mut result = Ok(());
        ui.horizontal(|ui| {
            if self.client.is_loading_offered() {
                ui.spinner();
                ui.label("loading augmentations...");
            } else if ui
                .button("Load from server")
                .on_hover_text("keeps order, selection, and values of known augmentations")
                .clicked()
            {
                self.client.request_offered(&ctrl.cfg.prj.augmentation);
            }
        });
        let aug_data = &mut ctrl.data.augmentation;
        ui.horizontal(|ui| {
            ui.checkbox(&mut aug_data.fix_seed, "fixed seed")
                .on_hover_text("otherwise, each augmentation uses a random seed");
            if aug_data.fix_seed {
                if self.seed_buffer.is_empty() {
                    self.seed_buffer = aug_data.seed.to_string();
                }
                if let (true, Some(seed)) =
                    process_number(ui, are_tools_active, "seed", &mut self.seed_buffer)
                {
                    aug_data.seed = seed;
                }
            }
        });
        if aug_data.pipeline.is_empty() {
            ui.label("No augmentations available, load them from the server.");
        } else {
            ui.label("Checked augmentations are applied from top to bottom.");
        }
        let n_steps = aug_data.pipeline.len();
        let mut move_up = None;
        let mut move_down = None;
        egui::CollapsingHeader::new("Augmentation Pipeline").show(ui, |ui| {
            for (idx, entry) in aug_data.pipeline.iter_mut().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(idx > 0, egui::Button::new("⏶").small())
                        .on_hover_text("apply earlier")
                        .clicked()
                    {
                        move_up = Some(idx);
                    }
                    if ui
                        .add_enabled(idx + 1 < n_steps, egui::Button::new("⏷").small())
                        .on_hover_text("apply later")
                        .clicked()
                    {
                        move_down = Some(idx);
                    }
                    let checkbox = ui.checkbox(&mut entry.active, &entry.step.name);
                    if !entry.step.description.is_empty() {
                        checkbox.on_hover_text(&entry.step.description);
                    }
                });
                if entry.step.parameters.keys().next().is_some() {
                    let buffers = self
                        .param_value_buffers
                        .entry(entry.step.name.clone())
                        .or_default();
                    ui.indent(("augmentation_step", &entry.step.name), |ui| {
                        egui::CollapsingHeader::new("parameters")
                            .id_salt(("augmentation_params", &entry.step.name))
                            .show(ui, |ui| {
                                entry.step.parameters = param_values_menu(
                                    ui,
                                    mem::take(&mut entry.step.parameters),
                                    "",
                                    buffers,
                                    are_tools_active,
                                );
                            });
                    });
                }
            }
        });
        if let Some(idx) = move_up {
            aug_data.move_up(idx);
        }
        if let Some(idx) = move_down {
            aug_data.move_down(idx);
        }
        ui.separator();
        egui::CollapsingHeader::new("Server settings").show(ui, |ui| {
            let cfg = &mut ctrl.cfg.prj.augmentation;
            text_edit_singleline(ui, &mut cfg.url, are_tools_active).on_hover_text("url");
            if self.timeout_buffer.is_empty() {
                self.timeout_buffer = cfg.timeout_s.to_string();
            }
            if let (true, Some(timeout)) = process_number(
                ui,
                are_tools_active,
                "timeout (s)",
                &mut self.timeout_buffer,
            ) {
                cfg.timeout_s = timeout;
            }
        });
        ui.separator();
        if self.client.is_augmenting() {
            ui.horizontal(|ui| {
                ui.spinner();
                if ui.button("Cancel").clicked() {
                    self.client.cancel();
                }
            });
        } else {
            let has_active = ctrl.data.augmentation.active_steps().next().is_some();
            let has_image = data_raw.meta_data.file_path_relative().is_some();
            if ui
                .add_enabled(has_active && has_image, egui::Button::new("Augment"))
                .on_hover_text("augments the current image and its annotations")
                .on_disabled_hover_text("needs a loaded image and a checked augmentation")
                .clicked()
            {
                result = self.augment(ctrl, data_raw);
            }
        }
        result
    }

    fn result_ui(&mut self, ui: &mut Ui, ctrl: &mut Control, data_raw: &DataRaw) -> RvResult<()> {
        let Some(view) = &self.result else {
            return Ok(());
        };
        let mut augment_again = false;
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.overlay, "overlay annotations");
            if self.client.is_augmenting() {
                ui.spinner();
            } else {
                augment_again = ui
                    .button("Augment again")
                    .on_hover_text("augments the current image with the current pipeline")
                    .clicked();
            }
            if ui
                .button("Fix seed")
                .on_hover_text(format!("use seed {} for further augmentations", view.seed))
                .clicked()
            {
                ctrl.data.augmentation.fix_seed = true;
                ctrl.data.augmentation.seed = view.seed;
                self.seed_buffer = view.seed.to_string();
            }
        });
        ui.label(format!("{} | seed {}", view.file_label, view.seed));
        if let Some(msg) = &view.msg {
            ui.label(msg);
        }
        if let Some(attributes) = &view.attributes
            && !attributes.is_empty()
        {
            egui::CollapsingHeader::new("attributes").show(ui, |ui| {
                let mut attributes = attributes.iter().collect::<Vec<_>>();
                attributes.sort_by_key(|(name, _)| *name);
                for (name, val) in attributes {
                    ui.label(format!("{name}: {}", ParamVal::from(val.clone())));
                }
            });
        }
        view.show_image(ui, self.overlay);
        if augment_again {
            self.augment(ctrl, data_raw)
        } else {
            Ok(())
        }
    }

    /// Shows the windows if open and processes responses of the server.
    pub fn ui(
        &mut self,
        ui: &mut Ui,
        ctrl: &mut Control,
        data_raw: &DataRaw,
        are_tools_active: &mut bool,
    ) -> RvResult<()> {
        let ctx = ui.ctx().clone();
        let mut errors: Vec<RvError> = vec![];
        if let Err(e) = self.check_responses(&ctx, ctrl) {
            errors.push(e);
        }
        let mut show = self.show;
        egui::Window::new("Augmentation")
            .open(&mut show)
            .show(&ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if let Err(e) = self.pipeline_ui(ui, ctrl, data_raw, are_tools_active) {
                        errors.push(e);
                    }
                });
            });
        self.show = show;
        let mut show_result = self.show_result && self.result.is_some();
        egui::Window::new("Augmented Image")
            .open(&mut show_result)
            .default_width(512.0)
            .resizable(true)
            .show(&ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if let Err(e) = self.result_ui(ui, ctrl, data_raw) {
                        errors.push(e);
                    }
                });
            });
        self.show_result = show_result;
        errors.into_iter().next().map_or(Ok(()), Err)
    }
}

#[cfg(test)]
use rvimage_domain::BbI;

#[test]
fn test_brush_overlay() {
    let mut canvas = Canvas::from_box(BbI::from_arr(&[1, 1, 2, 2]), 1.0);
    canvas.mask = vec![1, 0, 0, 1];
    // second canvas is partially outside of the image
    let outside = Canvas::from_box(BbI::from_arr(&[3, 2, 2, 2]), 1.0);
    let annos = InstanceAnnotations::from_elts_cats(vec![canvas, outside], vec![0, 1]);
    let colors = [[255, 0, 0], [0, 255, 0]];
    let overlay = brush_overlay(&annos, &colors, 4, 3);
    let red = rgb_2_clr(Some(&colors[0]), BRUSH_OVERLAY_ALPHA);
    let green = rgb_2_clr(Some(&colors[1]), BRUSH_OVERLAY_ALPHA);
    let expected = [
        [Color32::TRANSPARENT; 4],
        [
            Color32::TRANSPARENT,
            red,
            Color32::TRANSPARENT,
            Color32::TRANSPARENT,
        ],
        [Color32::TRANSPARENT, Color32::TRANSPARENT, red, green],
    ];
    assert_eq!(overlay.pixels(), expected.concat());
}
