#![deny(clippy::all)]
#![allow(clippy::cast_precision_loss)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::cast_sign_loss)]
#![forbid(unsafe_code)]
#![warn(clippy::indexing_slicing)]

use clap::Parser;

use egui::{
    Color32, Context, CornerRadius, CursorIcon, IconData, Pos2, Rect, Response, Sense, Shape,
    Stroke, StrokeKind, Style, TextureHandle, TextureOptions, Ui, Vec2, ViewportBuilder,
    ViewportCommand, Visuals,
    epaint::{CircleShape, PathShape, RectShape, TextShape},
    text::LayoutJob,
};
use image::{GenericImage, ImageBuffer, Rgb};
use imageproc::distance_transform::Norm;
use rvimage_domain::{
    BbF, BbI, BrushLine, Canvas, Line, Point, PtF, PtI, RvResult, ShapeF, TPtF, TPtI,
    access_mask_abs, to_rv,
};
use rvlib::{
    Annotation, BboxAnnotation, BrushAnnotation, Event, Events, GeoFig, ImageMeta,
    InstanceAnnotate, InstanceLabelDisplay, MainEventLoop, MetaData, Rot90ToolData, ThumbViews,
    UpdateImage, UpdatePermAnnos, UpdateThumbImages, UpdateTmpAnno, UpdateZoomBox, ViewMetaPair,
    cfg::{Cfg, ExportPath, ExportPathConnection},
    control::Control,
    file_util::{DEFAULT_HOMEDIR, osstr_to_str},
    result::trace_ok_err,
    time_scope, to_per_file_crowd,
    tools::{self, BBOX_NAME, BRUSH_NAME},
    tracing_setup,
    view::{self, ImageU8},
    write_coco,
};
use std::{iter, mem, ops::Deref, panic, path::Path, time::Instant};
use tracing::error;

mod detail {
    use std::sync::Arc;

    use egui::{Color32, ColorImage, Context, Image, Pos2, TextureHandle, TextureOptions, Vec2};
    use image::{ImageBuffer, Rgb};
    use rvimage_domain::{BbF, BbI, Canvas, PtF, PtI, TPtF, access_mask_abs};
    use rvlib::{color_with_intensity, view};

    pub(super) fn setup_custom_fonts(ctx: &egui::Context) {
        // Start with the default fonts (we will be adding to them rather than replacing them).
        let mut fonts = egui::FontDefinitions::default();

        // Install my own font (maybe supporting non-latin characters).
        // .ttf and .otf files supported.
        fonts.font_data.insert(
            "roboto_mono".to_owned(),
            Arc::new(egui::FontData::from_static(include_bytes!(
                "../resources/Roboto/RobotoMono-Regular.ttf"
            ))),
        );
        fonts.font_data.insert(
            "roboto".to_owned(),
            Arc::new(egui::FontData::from_static(include_bytes!(
                "../resources/Roboto/Roboto-Regular.ttf"
            ))),
        );

        // Put my font first (highest priority) for proportional text:
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "roboto".to_owned());

        // Put my font as last fallback for monospace:
        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .insert(1, "roboto_mono".to_owned());

        // Tell egui to use these fonts:
        ctx.set_fonts(fonts);
    }

    pub(super) fn clrim_2_handle(color_image: ColorImage, ctx: &Context) -> TextureHandle {
        ctx.load_texture("canvas", color_image, TextureOptions::NEAREST)
    }

    pub(super) fn handle_2_image<'a>(handle: &TextureHandle, size: [usize; 2]) -> Image<'a> {
        let size = egui::vec2(size[0] as f32, size[1] as f32);
        let sized_image = egui::load::SizedTexture::new(handle.id(), size);
        egui::Image::from_texture(sized_image)
    }

    pub(super) fn rgb_2_clr(rgb: Option<[u8; 3]>, alpha: u8) -> Color32 {
        if let Some(rgb) = rgb {
            Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], alpha)
        } else {
            Color32::from_rgba_unmultiplied(0, 0, 0, 0)
        }
    }

    pub(super) fn vec2_2_shape(v: Vec2) -> rvlib::ShapeI {
        rvlib::ShapeI::new(v.x as u32, v.y as u32)
    }

    pub(super) fn image_2_colorimage(im: &ImageBuffer<Rgb<u8>, Vec<u8>>) -> ColorImage {
        ColorImage::from_rgb([im.width() as usize, im.height() as usize], im.as_raw())
    }

    pub(super) fn orig_pos_2_egui_rect(
        p: PtF,
        offset: Pos2,
        shape_orig: rvlib::ShapeI,
        shape_view: rvlib::ShapeI,
        rect_size: Vec2,
        zoom_box: &Option<BbF>,
    ) -> Pos2 {
        let p = if let Some(zb) = zoom_box {
            view::project_on_bb(p, zb)
        } else {
            p
        };
        let p_view: PtF = view::pos_from_orig_pos(p, shape_orig, shape_view, zoom_box)
            .expect("After projection to zoombox it should be inside");
        let p_egui_rect_x = offset.x
            + view::scale_coord(p_view.x, shape_view.w.into(), TPtF::from(rect_size.x)) as f32;
        let p_egui_rect_y = offset.y
            + view::scale_coord(p_view.y, shape_view.h.into(), TPtF::from(rect_size.y)) as f32;
        Pos2::new(p_egui_rect_x, p_egui_rect_y)
    }

    pub(super) fn color_tf(intensity: TPtF, color: [u8; 3], alpha: u8) -> (Rgb<u8>, Color32) {
        let min_instensity = 0.3;
        let max_instensity = 1.0;
        let intensity_span = max_instensity - min_instensity;
        let viz_intensity = intensity * intensity_span + min_instensity;
        let color_rgb = color_with_intensity(Rgb(color), viz_intensity);
        let color_egui = rgb_2_clr(Some(color_rgb.0), alpha);
        (color_rgb, color_egui)
    }
    /// Blends the canvas into the view that shows the region `crop` of the original image.
    /// Each view pixel that displays at least one foreground pixel is blended exactly once.
    pub(super) fn canvas_to_view(
        canvas: &Canvas,
        im_view: &mut ImageBuffer<Rgb<u8>, Vec<u8>>,
        crop: BbI,
        fill_alpha: u8,
        color: Rgb<u8>,
    ) {
        let (view_w, view_h) = (im_view.width(), im_view.height());
        if crop.w == 0 || crop.h == 0 || view_w == 0 || view_h == 0 {
            return;
        }
        let x_start = canvas.bb.x.max(crop.x);
        let y_start = canvas.bb.y.max(crop.y);
        let x_end = (canvas.bb.x + canvas.bb.w).min(crop.x + crop.w);
        let y_end = (canvas.bb.y + canvas.bb.h).min(crop.y + crop.h);
        if x_start >= x_end || y_start >= y_end {
            return;
        }
        let to_view_x = |x| view::orig_px_to_view_px(x, crop.x, crop.w, view_w);
        let to_view_y = |y| view::orig_px_to_view_px(y, crop.y, crop.h, view_h);
        let (u_start, v_start) = (to_view_x(x_start), to_view_y(y_start));
        let n_u = (to_view_x(x_end - 1) - u_start + 1) as usize;
        let n_v = (to_view_y(y_end - 1) - v_start + 1) as usize;
        let mut is_covered = vec![false; n_u * n_v];
        for y in y_start..y_end {
            let v = (to_view_y(y) - v_start) as usize;
            for x in x_start..x_end {
                if access_mask_abs(&canvas.mask, canvas.bb, PtI { x, y }) > 0 {
                    let u = (to_view_x(x) - u_start) as usize;
                    if let Some(covered) = is_covered.get_mut(v * n_u + u) {
                        *covered = true;
                    }
                }
            }
        }
        let alpha = f32::from(fill_alpha) / 255.0;
        for (idx, _) in is_covered.iter().enumerate().filter(|(_, c)| **c) {
            let (u, v) = (u_start + (idx % n_u) as u32, v_start + (idx / n_u) as u32);
            if let Some(current_clr) = im_view.get_pixel_checked(u, v) {
                let mut clr = color.0;
                for (c, current) in clr.iter_mut().zip(current_clr.0) {
                    *c = (f32::from(*c) * alpha + f32::from(current) * (1.0 - alpha))
                        .round()
                        .clamp(0.0, 255.0) as u8;
                }
                im_view.put_pixel(u, v, Rgb(clr));
            }
        }
    }
}

fn add_thumb_ims<'a>(
    ui: &mut Ui,
    textures: impl Iterator<Item = &'a TextureHandle>,
    metas: impl Iterator<Item = &'a ImageMeta>,
    show_horizontally: bool,
) -> Option<&'a str> {
    let mut clicked_file_label = None;
    let mut add = |ui: &mut Ui, texture, meta: &'a ImageMeta| {
        let ui_image =
            detail::handle_2_image(texture, texture.resolution()).sense(Sense::click_and_drag());

        if ui.add(ui_image).clicked() {
            clicked_file_label = Some(meta.file_label.as_str());
        }
    };
    if show_horizontally {
        ui.horizontal(|ui| {
            for (texture, meta) in textures.zip(metas) {
                add(ui, texture, meta);
            }
        });
    } else {
        egui::Grid::new("thumb-attr-list").show(ui, |ui| {
            for (texture, meta) in textures.zip(metas) {
                if let Some(attrs) = &meta.attrs {
                    for (k, v) in attrs.iter() {
                        ui.label(k.to_string());
                        ui.label(v.to_string());
                    }
                }
                add(ui, texture, meta);
                ui.end_row();
            }
        });
    }
    clicked_file_label
}

fn button_height(ui: &egui::Ui) -> f32 {
    ui.text_style_height(&egui::TextStyle::Button) + 2.0 * ui.spacing().button_padding.y
}

fn log_line_color(
    level: tracing::Level,
    idx: usize,
    n_lines: usize,
    visuals: &egui::Visuals,
) -> Color32 {
    let is_weak = !n_lines.saturating_sub(1 + idx).is_multiple_of(2);
    match level {
        tracing::Level::ERROR => visuals.error_fg_color,
        tracing::Level::WARN => visuals.warn_fg_color,
        _ if is_weak => visuals.weak_text_color(),
        _ => visuals.text_color(),
    }
}

/// Resizable panel below the image with the last log lines. Returns true if hiding was requested.
fn show_log_panel(ui: &mut egui::Ui) -> bool {
    const VISIBLE_LINES: f32 = 3.0;
    let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
    let btn_height = button_height(ui);
    let spacing = ui.spacing().item_spacing.y;
    let margin = 2.0 * ui.spacing().window_margin.topf();
    let mut hide_clicked = false;
    egui::Panel::bottom("log_panel")
        .resizable(true)
        .default_size(btn_height + spacing + VISIBLE_LINES * (row_height + spacing) + margin)
        .min_size(btn_height + spacing + row_height + margin)
        .show(ui, |ui| {
            if ui.button("Hide Logs").clicked() {
                hide_clicked = true;
            }
            // copy to not hold the lock while drawing
            let lines = tracing_setup::with_gui_log(|lines| lines.clone());
            let n_lines = lines.len();
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for (idx, line) in lines.into_iter().enumerate() {
                        let color = log_line_color(line.level, idx, n_lines, ui.visuals());
                        let text = egui::RichText::new(line.text).monospace().color(color);
                        ui.add(egui::Label::new(text).wrap_mode(egui::TextWrapMode::Wrap));
                    }
                });
        });
    hide_clicked
}

const N_LAST_ITERATIONS: usize = 3;

type CollectedMouseEvents = (
    Vec<Event>,
    Option<Point<f64>>,
    Option<Point<f64>>,
    Option<Point<f64>>,
);

#[derive(Default)]
struct RvImageApp {
    event_loop: MainEventLoop,
    texture: Option<TextureHandle>,
    thumb_textures_prev: Vec<TextureHandle>,
    thumb_texture_im: Option<TextureHandle>,
    thumb_textures_next: Vec<TextureHandle>,
    perm_annos: Vec<Annotation>,
    tmp_anno: Option<Annotation>,
    zoom_box: Option<BbF>,
    im_orig: ImageU8,
    meta_orig: ImageMeta,
    im_view: ImageU8,
    // view without annotations, possibly downscaled to the screen resolution
    im_view_clean: ImageU8,
    // maximal size of the view image in physical pixels
    view_max_shape: Option<rvlib::ShapeI>,
    thumb_ims: ThumbViews,
    events: rvlib::Events,
    last_sensed_btncodes: rvlib::LastSensedBtns,
    t_last_iterations: [f64; N_LAST_ITERATIONS],
    egui_perm_bbox_shapes: Vec<Shape>,
    egui_perm_brush_shapes: Vec<Shape>,
    egui_tmp_shapes: [Option<Shape>; 2],
    image_rect: Option<Rect>,
    prev_image_rect_size: Option<Vec2>,
    request_file_label_to_load: Option<String>,
}

impl RvImageApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        // Customize egui here with cc.egui_ctx.set_fonts and cc.egui_ctx.set_visuals.
        // Install my own font (maybe supporting non-latin characters).
        // .ttf and .otf files supported.
        detail::setup_custom_fonts(&cc.egui_ctx);
        // Restore app state using cc.storage (requires the "persistence" feature).
        // Use the cc.gl (a glow::Context) to create graphics shaders and buffers that you can use
        // for e.g. egui::PaintCallback.
        Self::default()
    }
    fn shape_orig(&self) -> rvlib::ShapeI {
        rvlib::ShapeI::from_im(&self.im_orig)
    }
    /// Shape of the visible region of the original image. Coordinates on the view, e.g.,
    /// the mouse position on the view, are measured in pixels of the original image and
    /// do not depend on the actual, possibly downscaled, resolution of the view image.
    fn shape_view(&self) -> rvlib::ShapeI {
        self.crop_bb().shape()
    }
    fn crop_bb(&self) -> BbI {
        view::crop_bb(self.shape_orig(), self.zoom_box)
    }

    fn orig_pos_2_egui_rect(&self, p: PtF, offset: Pos2, rect_size: Vec2) -> Pos2 {
        detail::orig_pos_2_egui_rect(
            p,
            offset,
            self.shape_orig(),
            self.shape_view(),
            rect_size,
            &self.zoom_box,
        )
    }
    fn update_brush_anno_tmp(&mut self, anno: &BrushAnnotation) {
        let (color_rgb, _) = detail::color_tf(anno.canvas.intensity, anno.color, anno.fill_alpha);
        let crop = self.crop_bb();
        detail::canvas_to_view(
            &anno.canvas,
            &mut self.im_view,
            crop,
            anno.fill_alpha,
            color_rgb,
        );
    }
    fn update_bbox_anno(
        &self,
        anno: &BboxAnnotation,
        image_rect: &Rect,
    ) -> (egui::epaint::Shape, Color32) {
        let (fill_alpha, outline_thickness) = if anno.is_selected == Some(true) {
            (
                anno.fill_alpha.saturating_add(60),
                anno.outline.thickness + 2.0,
            )
        } else {
            (anno.fill_alpha, anno.outline.thickness)
        };
        let fill_rgb = detail::rgb_2_clr(anno.fill_color, fill_alpha);
        let mut draw_vec = anno
            .highlight_circles
            .iter()
            .map(|c| {
                let p = self.orig_pos_2_egui_rect(c.center, image_rect.min, image_rect.size());
                Shape::Circle(CircleShape::filled(p, c.radius as f32, Color32::WHITE))
            })
            .collect::<Vec<_>>();
        let outline_color = detail::rgb_2_clr(Some(anno.outline.color), anno.outline_alpha);
        match &anno.geofig {
            GeoFig::BB(bb) => {
                let stroke = Stroke::new(outline_thickness as f32, outline_color);
                let bb_min_rect =
                    self.orig_pos_2_egui_rect(bb.min(), image_rect.min, image_rect.size());
                let bb_max_rect =
                    self.orig_pos_2_egui_rect(bb.max(), image_rect.min, image_rect.size());
                draw_vec.push(Shape::Rect(RectShape::new(
                    Rect::from_min_max(bb_min_rect, bb_max_rect),
                    CornerRadius::ZERO,
                    fill_rgb,
                    stroke,
                    StrokeKind::Inside,
                )));
            }
            GeoFig::Poly(poly) => {
                let stroke = Stroke::new(
                    outline_thickness as f32,
                    detail::rgb_2_clr(Some(anno.outline.color), anno.outline_alpha),
                );
                let poly = if let Some(zb) = self.zoom_box {
                    poly.clone().intersect(zb).ok()
                } else {
                    Some(poly.clone())
                };
                if let Some(poly) = poly {
                    let egui_rect_points = poly
                        .points_iter()
                        .map(|p| self.orig_pos_2_egui_rect(p, image_rect.min, image_rect.size()))
                        .collect::<Vec<_>>();
                    draw_vec.push(Shape::Path(PathShape::closed_line(
                        egui_rect_points,
                        stroke,
                    )));
                }
            }
        }
        (Shape::Vec(draw_vec), outline_color)
    }
    fn text_shape(
        &self,
        color: Color32,
        ui: &egui::Ui,
        enclosing_bb: BbF,
        image_rect: &Rect,
        txt: impl ToString,
    ) -> TextShape {
        let color_th = 200;
        let n_channels_above_th = &(color.to_array())[0..3]
            .iter()
            .filter(|c| **c > color_th)
            .count();
        let bg_color = if *n_channels_above_th > 1 {
            Color32::BLACK
        } else {
            Color32::WHITE
        };

        let text_job = LayoutJob::single_section(
            txt.to_string(),
            egui::TextFormat {
                color,
                background: bg_color,
                ..Default::default()
            },
        );
        let galley = ui.ctx().fonts_mut(|f| f.layout_job(text_job));
        let x = enclosing_bb.min().x;
        let y = enclosing_bb.max().y;

        let p = self.orig_pos_2_egui_rect(PtF { x, y }, image_rect.min, image_rect.size());
        TextShape::new(p, galley, Color32::BLACK)
    }
    fn update_perm_annos(&mut self, image_rect: &Rect, ui: &Ui) {
        let shape_orig = self.shape_orig();
        let canvases = self
            .perm_annos
            .iter()
            .filter_map(|anno| match anno {
                Annotation::Brush(brush) => Some(brush),
                Annotation::Bbox(_) => None,
            })
            .flat_map(|anno| {
                let (color_rgb, _) = detail::color_tf(anno.canvas.intensity, anno.color, 255);
                let mut res = [None, None];
                if anno.is_selected == Some(true) {
                    let mask = ImageBuffer::from_vec(
                        anno.canvas.bb.w,
                        anno.canvas.bb.h,
                        anno.canvas.mask.clone(),
                    );

                    if let Some(mask) = mask {
                        let k = 5u8;
                        let expansion = TPtI::from(k / 2);
                        let new_bb = anno.canvas.bb.expand(expansion, expansion, shape_orig);
                        let mut selection_viz = ImageBuffer::new(new_bb.w, new_bb.h);
                        trace_ok_err(selection_viz.copy_from(&mask, expansion, expansion));
                        let selection_viz =
                            imageproc::morphology::dilate(&selection_viz, Norm::L1, k);
                        let selection_viz_canvas = Canvas {
                            mask: selection_viz.to_vec(),
                            bb: new_bb,
                            intensity: 1.0,
                        };
                        res[0] = Some((selection_viz_canvas, (Rgb([0, 0, 0]), 255, None, None)));
                    }
                }
                res[1] = Some((
                    anno.canvas.clone(),
                    (
                        color_rgb,
                        anno.fill_alpha,
                        Some(anno.instance_display_label),
                        anno.label.as_deref(),
                    ),
                ));
                res
            });
        let bbox_annos = self
            .perm_annos
            .iter()
            .filter_map(|anno| match anno {
                Annotation::Bbox(bbox) => {
                    // hide out of zoombox geos
                    if self.zoom_box.map(|zb| {
                        (0..3).any(|corner_idx| {
                            bbox.geofig.enclosing_bb().contains(zb.corner(corner_idx))
                        }) || (0..3)
                            .map(|corner_idx| bbox.geofig.enclosing_bb().corner(corner_idx))
                            .chain(iter::once(bbox.geofig.enclosing_bb().center_f().into()))
                            .any(|p| zb.contains(p))
                    }) == Some(false)
                    {
                        None
                    } else {
                        Some(bbox)
                    }
                }
                Annotation::Brush(_) => None,
            })
            .collect::<Vec<_>>();
        if let Some(first_bbox_anno) = bbox_annos.first() {
            let ild = first_bbox_anno.instance_label_display;
            match ild {
                InstanceLabelDisplay::None => {
                    self.egui_perm_bbox_shapes = bbox_annos
                        .into_iter()
                        .map(|anno| {
                            let (egui_shape, _) = self.update_bbox_anno(anno, image_rect);
                            egui_shape
                        })
                        .collect::<Vec<_>>();
                }
                InstanceLabelDisplay::CatLabel => {
                    self.egui_perm_bbox_shapes = bbox_annos
                        .into_iter()
                        .flat_map(|anno| {
                            let (egui_shape, color) = self.update_bbox_anno(anno, image_rect);
                            if let Some(label) = anno.label.as_deref() {
                                let text_shape = self.text_shape(
                                    color,
                                    ui,
                                    anno.geofig.enclosing_bb(),
                                    image_rect,
                                    label,
                                );
                                iter::once(egui_shape).chain(iter::once(Shape::Text(text_shape)))
                            } else {
                                iter::once(egui_shape).chain(iter::once(Shape::Noop))
                            }
                        })
                        .collect::<Vec<_>>();
                }
                _ => {
                    self.egui_perm_bbox_shapes = bbox_annos
                        .into_iter()
                        .enumerate()
                        .flat_map(|(i, anno)| {
                            let (egui_shape, color) = self.update_bbox_anno(anno, image_rect);
                            let text_shape = self.text_shape(
                                color,
                                ui,
                                anno.geofig.enclosing_bb(),
                                image_rect,
                                i,
                            );
                            iter::once(egui_shape).chain(iter::once(Shape::Text(text_shape)))
                        })
                        .collect::<Vec<_>>();
                }
            }
        } else {
            self.egui_perm_bbox_shapes = vec![];
        }

        // update texture with brush canvas
        let crop = self.crop_bb();
        let mut im_view = self.im_view_clean.clone();

        self.egui_perm_brush_shapes = vec![];
        for (i, (canvas, (color, fill_alpha, instance_label_display, label))) in
            canvases.flatten().enumerate()
        {
            detail::canvas_to_view(&canvas, &mut im_view, crop, fill_alpha, color);
            match instance_label_display {
                Some(InstanceLabelDisplay::None) | None => (),
                Some(InstanceLabelDisplay::CatLabel) => {
                    if let Some(label) = label {
                        let color = detail::rgb_2_clr(Some(color.0), fill_alpha);
                        let text_shape =
                            self.text_shape(color, ui, canvas.enclosing_bb(), image_rect, label);
                        self.egui_perm_brush_shapes.push(Shape::Text(text_shape));
                    }
                }
                _ => {
                    let color = detail::rgb_2_clr(Some(color.0), fill_alpha);
                    let text_shape =
                        self.text_shape(color, ui, canvas.enclosing_bb(), image_rect, i);
                    self.egui_perm_brush_shapes.push(Shape::Text(text_shape));
                }
            }
        }
        self.im_view = im_view;
    }
    fn draw_annos(&mut self, ui: &mut Ui, update_texture: bool) {
        if let Some(texture) = self.texture.as_mut()
            && update_texture
        {
            let im = detail::image_2_colorimage(&self.im_view);
            texture.set(im, TextureOptions::NEAREST);
        }
        ui.painter()
            .add(Shape::Vec(self.egui_perm_bbox_shapes.clone()));
        ui.painter()
            .add(Shape::Vec(self.egui_perm_brush_shapes.clone()));
        ui.painter().add(Shape::Vec(
            self.egui_tmp_shapes
                .iter()
                .flatten()
                .cloned()
                .collect::<Vec<_>>(),
        ));
    }

    /// Outlines the pixels a brush with `thickness` would cover at the mouse position.
    fn draw_brush_cursor(
        &self,
        ui: &Ui,
        image_response: &Response,
        mouse_pos: Option<PtF>,
        thickness: TPtF,
    ) {
        if !image_response.hovered() {
            return;
        }
        // ctrl and alt switch to selection mode. The modifiers are queried directly from egui,
        // since rvlib's events contain them only in frames with key or mouse button events.
        let is_selecting = ui.input(|i| i.modifiers.ctrl || i.modifiers.command || i.modifiers.alt);
        if is_selecting {
            return;
        }
        let Some(mp) = mouse_pos else {
            return;
        };
        let line = BrushLine {
            line: Line::from(mp),
            intensity: 1.0,
            thickness,
        };
        let shape_orig = self.shape_orig();
        let Ok(canvas) = Canvas::new(&line, shape_orig, None) else {
            return;
        };
        let rect = image_response.rect;
        let crop = self.crop_bb();
        if crop.w == 0 || crop.h == 0 {
            return;
        }
        let scale_x = rect.width() / crop.w as f32;
        let scale_y = rect.height() / crop.h as f32;
        let to_egui = |x: u32, y: u32| {
            Pos2::new(
                rect.min.x + (x as f32 - crop.x as f32) * scale_x,
                rect.min.y + (y as f32 - crop.y as f32) * scale_y,
            )
        };
        let bb = canvas.bb;
        let is_fg = |x: i64, y: i64| {
            x >= i64::from(bb.x)
                && y >= i64::from(bb.y)
                && x < i64::from(bb.x + bb.w)
                && y < i64::from(bb.y + bb.h)
                && access_mask_abs(
                    &canvas.mask,
                    bb,
                    PtI {
                        x: x as u32,
                        y: y as u32,
                    },
                ) > 0
        };
        let mut segments = vec![];
        for y in bb.y_range() {
            for x in bb.x_range() {
                let (xi, yi) = (i64::from(x), i64::from(y));
                if is_fg(xi, yi) {
                    if !is_fg(xi, yi - 1) {
                        segments.push([to_egui(x, y), to_egui(x + 1, y)]);
                    }
                    if !is_fg(xi, yi + 1) {
                        segments.push([to_egui(x, y + 1), to_egui(x + 1, y + 1)]);
                    }
                    if !is_fg(xi - 1, yi) {
                        segments.push([to_egui(x, y), to_egui(x, y + 1)]);
                    }
                    if !is_fg(xi + 1, yi) {
                        segments.push([to_egui(x + 1, y), to_egui(x + 1, y + 1)]);
                    }
                }
            }
        }
        let painter = ui.painter().with_clip_rect(rect);
        for stroke in [
            Stroke::new(3.0, Color32::BLACK),
            Stroke::new(1.0, Color32::WHITE),
        ] {
            painter.extend(
                segments
                    .iter()
                    .map(|segment| Shape::line_segment(*segment, stroke)),
            );
        }
        // keep a visible pointer if the outline is too small to be seen
        let cursor_icon = if bb.w as f32 * scale_x < 8.0 {
            CursorIcon::Crosshair
        } else {
            CursorIcon::None
        };
        ui.ctx().set_cursor_icon(cursor_icon);
    }

    fn collect_mouse_events(
        &mut self,
        ui: &mut Ui,
        image_response: &Response,
    ) -> CollectedMouseEvents {
        let rect_size = image_response.rect.size();
        let offset_x = image_response.rect.min.x;
        let offset_y = image_response.rect.min.y;
        let egui_pos_2_view_pos = |mp_egui: Pos2| {
            view::pos_2_orig_pos(
                (
                    TPtF::from(mp_egui.x - offset_x),
                    TPtF::from(mp_egui.y - offset_y),
                )
                    .into(),
                self.shape_view(),
                detail::vec2_2_shape(rect_size),
                &None,
            )
        };
        let view_pos_2_orig_pos = |mp_view| {
            view::pos_2_orig_pos(
                mp_view,
                self.shape_orig(),
                self.shape_view(),
                &self.zoom_box,
            )
        };
        let mouse_pos_on_view = image_response.hover_pos().map(egui_pos_2_view_pos);
        let mouse_pos = mouse_pos_on_view.map(view_pos_2_orig_pos);
        let press_pos = image_response
            .drag_started()
            .then(|| ui.input(|i| i.pointer.press_origin()))
            .flatten()
            .map(egui_pos_2_view_pos)
            .map(view_pos_2_orig_pos);
        let mouse_events =
            rvlib::map_mouse_events(ui, &mut self.last_sensed_btncodes, image_response);

        (mouse_events, mouse_pos, mouse_pos_on_view, press_pos)
    }

    fn add_image(&mut self, fraction_h: f32, ui: &mut Ui) -> Option<Response> {
        self.texture.as_ref().map(|texture| {
            let ui_image = detail::handle_2_image(
                texture,
                [self.shape_view().w as usize, self.shape_view().h as usize],
            )
            .fit_to_fraction([1.0, fraction_h].into())
            .sense(Sense::click_and_drag());

            ui.add(ui_image)
        })
    }
    fn update_texture(&mut self, ctx: &Context) {
        let crop = self.crop_bb();
        let view_shape = view::fit_view_shape(crop.shape(), self.view_max_shape);
        self.im_view_clean = view::from_orig_scaled(&self.im_orig, crop, view_shape);
        self.im_view = self.im_view_clean.clone();
        self.texture = Some(detail::clrim_2_handle(
            detail::image_2_colorimage(&self.im_view),
            ctx,
        ));
    }
    /// Recomputes the view if its resolution does not fit the available screen space anymore.
    /// Returns true if the view has been recomputed.
    fn check_view_resolution(&mut self, ui: &Ui) -> bool {
        let available = ui.available_size() * ui.ctx().pixels_per_point();
        if !(available.x.is_finite() && available.y.is_finite())
            || available.x < 1.0
            || available.y < 1.0
        {
            return false;
        }
        self.view_max_shape = Some(rvlib::ShapeI::new(
            available.x.ceil() as u32,
            available.y.ceil() as u32,
        ));
        let desired = view::fit_view_shape(self.shape_view(), self.view_max_shape);
        let current = rvlib::ShapeI::from_im(&self.im_view_clean);
        if self.texture.is_some() && view::is_view_rebuild_needed(current, desired) {
            time_scope!("update_texture_resolution");
            self.update_texture(ui.ctx());
            true
        } else {
            false
        }
    }
    fn update_thumb_textures(&mut self, ctx: &Context) {
        let totxtr = |ims: &[ViewMetaPair]| {
            ims.iter()
                .map(|im| detail::clrim_2_handle(detail::image_2_colorimage(&im.im), ctx))
                .collect()
        };
        self.thumb_textures_prev = totxtr(&self.thumb_ims.prev_ims);
        if let Some(im) = &self.thumb_ims.im {
            self.thumb_texture_im = Some(detail::clrim_2_handle(
                detail::image_2_colorimage(&im.im),
                ctx,
            ));
        }
        self.thumb_textures_next = totxtr(&self.thumb_ims.next_ims);
    }
}

impl eframe::App for RvImageApp {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        time_scope!("one_full_update");
        let start = Instant::now();
        ui.ctx().options_mut(|o| {
            o.zoom_with_keyboard = false;
        });
        let res = {
            time_scope!("one_iteration");
            self.event_loop.one_iteration(
                &self.events,
                self.image_rect
                    .map(|ir| ShapeF::new(ir.width().into(), ir.height().into())),
                mem::take(&mut self.tmp_anno),
                self.request_file_label_to_load.as_deref(),
                ui,
            )
        };
        self.request_file_label_to_load = None;
        if let Ok((update_view, show_main_image, show_thumbs, prj_name)) = res {
            let title = if prj_name.is_empty() {
                "RV Image".to_string()
            } else {
                format!("RV Image - {prj_name}")
            };
            ui.ctx().send_viewport_cmd(ViewportCommand::Title(title));
            let mut zoom_box_update = false;
            let show_logs = self.event_loop.show_logs();
            if show_logs && show_log_panel(ui) {
                self.event_loop.set_show_logs(false);
            }
            egui::CentralPanel::default().show(ui, |ui| {
                let scroll_max_height = if show_logs {
                    ui.available_height()
                } else {
                    (ui.available_height() - button_height(ui) - ui.spacing().item_spacing.y)
                        .max(0.0)
                };
                egui::ScrollArea::both()
                    .max_height(scroll_max_height)
                    .show(ui, |ui| {
                        if self.check_view_resolution(ui) {
                            zoom_box_update = true;
                        }
                        if let UpdateZoomBox::Yes(zb) = update_view.zoom_box
                            && self.zoom_box != zb
                        {
                            time_scope!("update_texture_zb");
                            self.zoom_box = zb;
                            self.update_texture(ui.ctx());
                            zoom_box_update = true;
                        }
                        if let UpdateImage::Yes(im) = update_view.image {
                            time_scope!("update_texture_image");
                            self.im_orig = im.im;
                            self.meta_orig = im.meta;
                            self.update_texture(ui.ctx());
                        }
                        if let UpdateThumbImages::Yes(thumb_ims) = update_view.thumb_ims {
                            self.thumb_ims = thumb_ims;
                            self.update_thumb_textures(ui.ctx());
                        }
                        let it_per_s = 1.0
                            / (self.t_last_iterations.iter().sum::<f64>()
                                / N_LAST_ITERATIONS as f64);
                        let it_str = if it_per_s > 200.0 {
                            "200+".to_string()
                        } else {
                            format!("{}", it_per_s.round())
                        };
                        self.events = Events::default().events(rvlib::map_key_events(ui));
                        if let Some(info) = update_view.image_info {
                            ui.add(
                                egui::Label::new(egui::RichText::new(info.filename).monospace())
                                    .truncate(),
                            );
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(format!(
                                        "{} | {} | {} | {} it/s",
                                        info.pixel_value,
                                        info.shape_info,
                                        info.zoom_box_coords,
                                        it_str
                                    ))
                                    .monospace(),
                                )
                                .truncate(),
                            );

                            let show_horizontally = show_main_image;
                            if show_thumbs {
                                let (appendee_im, appendee_meta) = if show_main_image {
                                    (None, None)
                                } else {
                                    (
                                        self.thumb_texture_im.as_ref(),
                                        self.thumb_ims.im.as_ref().map(|im| &im.meta),
                                    )
                                };
                                let prev_iter = self
                                    .thumb_textures_prev
                                    .iter()
                                    .chain(iter::once(appendee_im).flatten());
                                let prev_iter_meta = self
                                    .thumb_ims
                                    .prev_ims
                                    .iter()
                                    .map(|im| &im.meta)
                                    .chain(iter::once(appendee_meta).flatten());
                                let clicked_file_label =
                                    add_thumb_ims(ui, prev_iter, prev_iter_meta, show_horizontally);
                                if let Some(cfl) = clicked_file_label {
                                    self.request_file_label_to_load = Some(cfl.to_string());
                                }
                            }
                            let fraction_h = if !self.thumb_textures_prev.is_empty()
                                && !self.thumb_textures_next.is_empty()
                            {
                                0.75
                            } else if !self.thumb_textures_prev.is_empty()
                                || !self.thumb_textures_next.is_empty()
                            {
                                0.875
                            } else {
                                1.0
                            };
                            let mut image_surrounding_rect = ui.max_rect();
                            image_surrounding_rect.max.y = image_surrounding_rect.min.y
                                + ui.available_height() * (fraction_h * 10.0f32).ceil() / 10.0;
                            let image_response = if show_main_image {
                                self.add_image(fraction_h, ui)
                            } else {
                                None
                            };
                            if show_thumbs {
                                let clicked_file_label = add_thumb_ims(
                                    ui,
                                    self.thumb_textures_next.iter(),
                                    self.thumb_ims.next_ims.iter().map(|im| &im.meta),
                                    show_horizontally,
                                );
                                if let Some(cfl) = clicked_file_label {
                                    self.request_file_label_to_load = Some(cfl.to_string());
                                }
                            }
                            let mut update_texture = false;
                            if let Some(ir) = image_response {
                                // react to resizing the image rect
                                if self.prev_image_rect_size != Some(ir.rect.size())
                                    || zoom_box_update
                                {
                                    self.prev_image_rect_size = Some(ir.rect.size());

                                    time_scope!("update_perm_annos_resize");

                                    self.update_perm_annos(&ir.rect, ui);
                                    update_texture = true;

                                    self.image_rect = Some(image_surrounding_rect);
                                }
                                let (mouse_events, mouse_pos, mouse_pos_on_view, press_pos) =
                                    self.collect_mouse_events(ui, &ir);
                                self.events = mem::take(&mut self.events)
                                    .events(mouse_events)
                                    .mousepos_orig(mouse_pos)
                                    .mousepos_view(mouse_pos_on_view)
                                    .presspos_orig(press_pos);
                                if let UpdatePermAnnos::Yes(perm_annos) = update_view.perm_annos {
                                    time_scope!("update_perm_annos_new");
                                    self.perm_annos = perm_annos;
                                    self.update_perm_annos(&ir.rect, ui);
                                    update_texture = true;
                                }
                                match update_view.tmp_annos {
                                    UpdateTmpAnno::Yes(anno) => {
                                        time_scope!("update_tmp_annos");
                                        self.egui_tmp_shapes = [None, None];
                                        match &anno {
                                            Annotation::Brush(brush) => {
                                                self.update_brush_anno_tmp(brush);
                                                update_texture = true;
                                            }
                                            Annotation::Bbox(bbox) => {
                                                let (egui_shape, _) =
                                                    self.update_bbox_anno(bbox, &ir.rect);
                                                self.egui_tmp_shapes[1] = Some(egui_shape);
                                            }
                                        }
                                        self.tmp_anno = Some(anno);
                                    }
                                    UpdateTmpAnno::No => {
                                        self.egui_tmp_shapes = [None, None];
                                    }
                                }
                                {
                                    time_scope!("draw_annos");
                                    self.draw_annos(ui, update_texture);
                                }
                                if let Some(thickness) = update_view.brush_cursor_thickness {
                                    self.draw_brush_cursor(ui, &ir, mouse_pos, thickness);
                                }
                            };
                        }
                    });
                if !show_logs {
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                        if ui.button("Show Logs").clicked() {
                            self.event_loop.set_show_logs(true);
                        }
                    });
                }
            });
        }

        #[allow(clippy::indexing_slicing)]
        {
            for i in 0..(N_LAST_ITERATIONS - 1) {
                self.t_last_iterations[i] = self.t_last_iterations[i + 1];
            }
            if let Some(last) = self.t_last_iterations.last_mut() {
                *last = start.elapsed().as_secs_f64()
            }
        }
    }
}

#[derive(Parser)]
struct Cli {
    in_prj_path: Option<std::path::PathBuf>,
    out_folder: Option<std::path::PathBuf>,
    #[arg(short, long)]
    per_file_crowd: bool,
    #[arg(short, long)]
    double_check_shape: bool,
}
fn export_coco_path(
    in_prj_path: &Path,
    out_folder: &Path,
    name: &'static str,
) -> RvResult<ExportPath> {
    Ok(ExportPath {
        path: out_folder.join(format!(
            "{}_coco_{name}.json",
            osstr_to_str(in_prj_path.file_stem()).map_err(to_rv)?
        )),
        conn: ExportPathConnection::Local,
    })
}
fn export_coco_via_cli(
    in_prj_path: &Path,
    out_folder: &Path,
    per_file_crowd: bool,
    double_check_shape: bool,
) -> RvResult<(Vec<ExportPath>, MetaData, Option<Rot90ToolData>)> {
    let mut ctrl = Control::default();
    let cfg = Cfg::with_unique_folders();
    ctrl.cfg = cfg;
    let tdm = ctrl.load(in_prj_path.to_path_buf())?;
    let meta_data = ctrl.meta_data(None, None);
    let rot90 = tdm
        .get(tools::ROT90_NAME)
        .and_then(|d| d.specifics.rot90().ok());
    let mut handles = vec![];
    let mut export_paths = vec![];
    if let Some(tools_data) = tdm.get(BBOX_NAME) {
        let export_path = export_coco_path(in_prj_path, out_folder, BBOX_NAME)?;
        tracing::info!("{:?}", export_path.path);
        let (_, handle) = write_coco(
            &meta_data,
            tools_data.specifics.bbox()?.clone(),
            rot90,
            &export_path,
            double_check_shape,
        )?;
        export_paths.push(export_path);
        handles.push(handle);
    }
    if let Some(tools_data) = tdm.get(BRUSH_NAME) {
        let export_path = export_coco_path(in_prj_path, out_folder, BRUSH_NAME)?;
        tracing::info!("{:?}", export_path.path);
        let mut brush_data = tools_data.specifics.brush()?.clone();
        if per_file_crowd {
            to_per_file_crowd(&mut brush_data.annotations_map);
        }
        let (_, handle) = write_coco(
            &meta_data,
            brush_data,
            rot90,
            &export_path,
            double_check_shape,
        )?;
        handles.push(handle);
        export_paths.push(export_path);
    }
    for handle in handles {
        handle.join().map_err(to_rv)??;
    }
    Ok((export_paths, meta_data, rot90.cloned()))
}
fn main() {
    let _guard_flush_to_logfile = tracing_setup::tracing_setup();
    if let Err(e) = panic::catch_unwind(|| {
        let cli = Cli::parse();
        if let (Some(in_prj_path), Some(out_folder)) = (cli.in_prj_path, cli.out_folder) {
            trace_ok_err(export_coco_via_cli(
                &in_prj_path,
                &out_folder,
                cli.per_file_crowd,
                cli.double_check_shape,
            ));
        } else {
            let icon_bytes = include_bytes!("../resources/rvimage-logo.png");
            let icon_image = image::load_from_memory(icon_bytes).unwrap();
            let icon_image = icon_image.to_rgba8();
            let icon_image_raw: &[u8] = icon_image.as_ref();
            let icon = IconData {
                width: icon_image.width() as u32,
                height: icon_image.height() as u32,
                rgba: icon_image_raw.to_vec(),
            };
            let native_options = eframe::NativeOptions {
                viewport: ViewportBuilder::default().with_icon(icon),
                ..Default::default()
            };
            if let Err(e) = eframe::run_native(
                "RV Image",
                native_options,
                Box::new(|cc| {
                    if let Ok(cfg) = Cfg::read(&DEFAULT_HOMEDIR) {
                        let viz = if cfg.usr.darkmode == Some(true) {
                            Visuals::dark()
                        } else {
                            Visuals::light()
                        };
                        let mut style = Style {
                            visuals: viz,
                            ..Style::default()
                        };
                        style.interaction.tooltip_delay = 0.01;
                        cc.egui_ctx.set_global_style(style);
                    }
                    Ok(Box::new(RvImageApp::new(cc)))
                }),
            ) {
                error!("{e:?}");
            }
        }
    }) {
        let panic_s = e
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| e.downcast_ref::<&'static str>().map(Deref::deref));
        tracing::error!("{:?}", panic_s);
        let b = tracing_setup::BACKTRACE
            .with(|b| b.borrow_mut().take())
            .unwrap();
        tracing::error!("{:?}", b);
    }
}

#[cfg(test)]
use {
    rvlib::{defer_file_removal, defer_folder_removal, file_util::DEFAULT_TMPDIR, read_coco},
    std::fs,
    std::path::PathBuf,
};

#[test]
fn test_ctrl_s_without_image() {
    use eframe::App;
    use rvlib::KeyCode;

    let mut cfg = Cfg::with_unique_folders();
    let home_folder = PathBuf::from(cfg.home_folder());
    defer_folder_removal!(&home_folder);
    let prj_path = home_folder.join("without-image.rvi");
    cfg.set_current_prj_path(prj_path.clone());
    cfg.usr.n_autosaves = None;
    cfg.usr.wand_many_headers = Some("Bearer regression-token".into());
    let mut ctrl = Control::default();
    ctrl.cfg = cfg;
    let mut app = RvImageApp {
        event_loop: MainEventLoop::from_control(ctrl),
        texture: None,
        thumb_textures_prev: Vec::new(),
        thumb_texture_im: None,
        thumb_textures_next: Vec::new(),
        perm_annos: Vec::new(),
        tmp_anno: None,
        zoom_box: None,
        im_orig: Default::default(),
        meta_orig: Default::default(),
        im_view: Default::default(),
        im_view_clean: Default::default(),
        view_max_shape: None,
        thumb_ims: Default::default(),
        events: Events::default(),
        last_sensed_btncodes: Default::default(),
        t_last_iterations: [0.0; N_LAST_ITERATIONS],
        egui_perm_bbox_shapes: Vec::new(),
        egui_perm_brush_shapes: Vec::new(),
        egui_tmp_shapes: [None, None],
        image_rect: None,
        prev_image_rect_size: None,
        request_file_label_to_load: None,
    };
    let ctx = Context::default();
    ctx.options_mut(|options| {
        options.max_passes = std::num::NonZeroUsize::new(1).unwrap();
    });
    let mut frame = eframe::Frame::_new_kittest();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.ui(ui, &mut frame));
    output.textures_delta.clear();
    assert!(app.image_rect.is_none());
    assert!(!prj_path.exists());

    let mut output = ctx.run_ui(
        egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::S,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::CTRL,
            }],
            ..Default::default()
        },
        |ui| app.ui(ui, &mut frame),
    );
    output.textures_delta.clear();
    assert!(app.events.held_ctrl());
    assert!(app.events.pressed(KeyCode::S));

    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.ui(ui, &mut frame));
    output.textures_delta.clear();
    app.event_loop.wait_for_save();
    assert!(prj_path.exists());
    let saved = Cfg::read(&home_folder).unwrap();
    assert_eq!(
        saved.usr.wand_many_headers.as_deref(),
        Some("Bearer regression-token")
    );
    assert!(!app.events.pressed(KeyCode::S));
}

#[test]
fn test_coco() {
    let in_prj_path = PathBuf::from("resources/test_data/rvprj_v4-0.json");
    let test_file = in_prj_path.parent().unwrap().join("tmp-test.rvi");
    defer_file_removal!(&test_file);
    fs::copy(&in_prj_path, &test_file).unwrap();
    let tmp_folder = DEFAULT_TMPDIR.join("convertcocotest");
    std::fs::create_dir_all(&tmp_folder).unwrap();
    defer_folder_removal!(&tmp_folder);
    let (export_path, meta_data, rot90) =
        export_coco_via_cli(&test_file, &tmp_folder, true, false).unwrap();
    let files = tmp_folder
        .read_dir()
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();

            entry.path()
        })
        .collect::<Vec<_>>();
    files
        .iter()
        .find(|f| osstr_to_str(f.file_stem()).unwrap().contains(BBOX_NAME))
        .unwrap();
    files
        .iter()
        .find(|f| osstr_to_str(f.file_stem()).unwrap().contains(BRUSH_NAME))
        .unwrap();
    for ep in export_path {
        read_coco(&meta_data, &ep, rot90.as_ref()).unwrap();
    }
}

#[test]
fn test_canvas_to_view() {
    // a vertical line of width 1 in a 20x20 image
    let canvas = Canvas {
        mask: vec![1; 20],
        bb: BbI::from_arr(&[7, 0, 1, 20]),
        intensity: 1.0,
    };
    let crop = BbI::from_arr(&[0, 0, 20, 20]);
    let white = Rgb([255, 255, 255]);

    // full resolution
    let mut im_view = ImageU8::new(20, 20);
    detail::canvas_to_view(&canvas, &mut im_view, crop, 128, white);
    assert_eq!(im_view.get_pixel(7, 3), &Rgb([128, 128, 128]));
    assert_eq!(im_view.get_pixel(6, 3), &Rgb([0, 0, 0]));

    // downscaled by 4, each covered view pixel is blended once and the thin line stays visible
    let mut im_view = ImageU8::new(5, 5);
    detail::canvas_to_view(&canvas, &mut im_view, crop, 128, white);
    for v in 0..5 {
        assert_eq!(im_view.get_pixel(1, v), &Rgb([128, 128, 128]));
        assert_eq!(im_view.get_pixel(2, v), &Rgb([0, 0, 0]));
    }

    // zoomed, only the visible part is drawn at the shifted position
    let crop = BbI::from_arr(&[5, 10, 10, 10]);
    let mut im_view = ImageU8::new(10, 10);
    detail::canvas_to_view(&canvas, &mut im_view, crop, 255, white);
    assert_eq!(im_view.get_pixel(2, 0), &white);
    assert_eq!(im_view.get_pixel(2, 9), &white);
    assert_eq!(im_view.get_pixel(3, 5), &Rgb([0, 0, 0]));
}

#[cfg(test)]
fn find_text_rect(shapes: &[Shape], target: &str) -> Option<Rect> {
    for shape in shapes {
        match shape {
            Shape::Text(text) if text.galley.text() == target => {
                return Some(text.visual_bounding_rect());
            }
            Shape::Vec(inner) => {
                if let Some(rect) = find_text_rect(inner, target) {
                    return Some(rect);
                }
            }
            _ => {}
        }
    }
    None
}

#[test]
fn test_log_panel_toggle() {
    use eframe::App;

    let cfg = Cfg::with_unique_folders();
    let home_folder = PathBuf::from(cfg.home_folder());
    defer_folder_removal!(&home_folder);
    let mut ctrl = Control::default();
    ctrl.cfg = cfg;
    let mut app = RvImageApp {
        event_loop: MainEventLoop::from_control(ctrl),
        texture: None,
        thumb_textures_prev: Vec::new(),
        thumb_texture_im: None,
        thumb_textures_next: Vec::new(),
        perm_annos: Vec::new(),
        tmp_anno: None,
        zoom_box: None,
        im_orig: Default::default(),
        meta_orig: Default::default(),
        im_view: Default::default(),
        im_view_clean: Default::default(),
        view_max_shape: None,
        thumb_ims: Default::default(),
        events: Events::default(),
        last_sensed_btncodes: Default::default(),
        t_last_iterations: [0.0; N_LAST_ITERATIONS],
        egui_perm_bbox_shapes: Vec::new(),
        egui_perm_brush_shapes: Vec::new(),
        egui_tmp_shapes: [None, None],
        image_rect: None,
        prev_image_rect_size: None,
        request_file_label_to_load: None,
    };

    let screen_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
    let ctx = Context::default();
    ctx.options_mut(|options| {
        options.max_passes = std::num::NonZeroUsize::new(1).unwrap();
    });
    let mut frame = eframe::Frame::_new_kittest();

    let mut run_frame = |events: Vec<egui::Event>, app: &mut RvImageApp| -> Vec<Shape> {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen_rect),
                events,
                ..Default::default()
            },
            |ui| app.ui(ui, &mut frame),
        );
        output.textures_delta.clear();
        output.shapes.into_iter().map(|cs| cs.shape).collect()
    };

    let click_at =
        |pos: Pos2,
         app: &mut RvImageApp,
         run_frame: &mut dyn FnMut(Vec<egui::Event>, &mut RvImageApp) -> Vec<Shape>| {
            run_frame(
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                app,
            );
            run_frame(
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                app,
            )
        };

    // Visible by default at startup with "Hide Logs" button and no "Logs" label or "Show Logs" button.
    let shapes = run_frame(vec![], &mut app);
    assert!(app.event_loop.show_logs());
    assert!(find_text_rect(&shapes, "Logs").is_none());
    assert!(find_text_rect(&shapes, "Show Logs").is_none());
    let hide_rect = find_text_rect(&shapes, "Hide Logs").expect("Hide Logs button should exist");

    // Clicking "Hide Logs" hides the bottom panel, persists to user config, and shows "Show Logs" at the bottom.
    click_at(hide_rect.center(), &mut app, &mut run_frame);
    let shapes = run_frame(vec![], &mut app);
    assert!(!app.event_loop.show_logs());
    assert!(find_text_rect(&shapes, "Hide Logs").is_none());
    let show_rect = find_text_rect(&shapes, "Show Logs").expect("Show Logs button should exist");
    assert!(show_rect.center().y > hide_rect.center().y);
    assert!(Cfg::read(&home_folder).unwrap().usr.hide_logs);

    // Clicking "Show Logs" restores the bottom panel and persists to user config.
    click_at(show_rect.center(), &mut app, &mut run_frame);
    let shapes = run_frame(vec![], &mut app);
    assert!(app.event_loop.show_logs());
    assert!(find_text_rect(&shapes, "Show Logs").is_none());
    assert!(find_text_rect(&shapes, "Hide Logs").is_some());
    assert!(!Cfg::read(&home_folder).unwrap().usr.hide_logs);
}

#[test]
fn test_log_line_color() {
    for visuals in [Visuals::light(), Visuals::dark()] {
        for n_lines in 1..=4 {
            assert_eq!(
                log_line_color(tracing::Level::INFO, n_lines - 1, n_lines, &visuals),
                visuals.text_color()
            );
            if n_lines >= 2 {
                assert_eq!(
                    log_line_color(tracing::Level::INFO, n_lines - 2, n_lines, &visuals),
                    visuals.weak_text_color()
                );
            }
            if n_lines >= 3 {
                assert_eq!(
                    log_line_color(tracing::Level::INFO, n_lines - 3, n_lines, &visuals),
                    visuals.text_color()
                );
            }
        }
        assert_eq!(
            log_line_color(tracing::Level::WARN, 0, 2, &visuals),
            visuals.warn_fg_color
        );
        assert_eq!(
            log_line_color(tracing::Level::ERROR, 0, 2, &visuals),
            visuals.error_fg_color
        );
    }
}
