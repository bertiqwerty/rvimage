use std::{
    io::Cursor,
    mem,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageFormat};
use rvimage_domain::{Canvas, GeoFig, RvResult, rverr, to_rv};
use serde::{Deserialize, Serialize};

use crate::{
    cfg::AugmentationCfg,
    get_annos_from_tdm, get_labelinfo_from_tdm,
    parameters::{CategorizedParamMap, ParamMap, ParamMapUntagged},
    rest_data::RestData,
    result::trace_ok_err,
    tools::{
        ATTRIBUTES_NAME, BBOX_NAME, BRUSH_NAME,
        wand::{AnnosWithInfo, WandAnnotationsInput},
    },
    tools_data::{
        AccessInstanceData, InstanceAnnotate, LabelInfo, annotations::InstanceAnnotations,
    },
    wand_many::ServerResponse,
    world::DataRaw,
};

const AUGMENTATIONS_ENDPOINT: &str = "augmentations";
const AUGMENT_ENDPOINT: &str = "augment";

/// Offered by a server via `GET /augmentations` and sent back as element of the pipeline of
/// `POST /augment` if active.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct AugmentationStep {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub parameters: CategorizedParamMap,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PipelineEntry {
    pub active: bool,
    pub step: AugmentationStep,
}

/// Persisted in the project file.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct AugmentationData {
    /// Active steps are applied in this order.
    pub pipeline: Vec<PipelineEntry>,
    /// Otherwise, a random seed is used for each request.
    pub fix_seed: bool,
    pub seed: u64,
}
/// The parameters of `offered` with the values of `current` where name and type match.
fn keep_values(offered: CategorizedParamMap, current: CategorizedParamMap) -> CategorizedParamMap {
    let (mut params, categories) = offered.into_parts();
    let (current_params, mut current_categories) = current.into_parts();
    for (name, val) in params.iter_mut() {
        if let Some(cur) = current_params.get(name)
            && mem::discriminant(cur) == mem::discriminant(val)
        {
            *val = cur.clone();
        }
    }
    let categories = categories
        .into_iter()
        .map(|(name, cat)| {
            let cur = current_categories.remove(&name).unwrap_or_default();
            (name, keep_values(cat, cur))
        })
        .collect();
    CategorizedParamMap::from_parts(params, categories)
}

impl AugmentationData {
    /// Keeps order, activation, and parameter values of steps that are still offered,
    /// appends new steps inactive, and removes steps that are not offered anymore.
    pub fn update_from_server(&mut self, mut augs: Vec<AugmentationStep>) {
        let mut pipeline = Vec::with_capacity(augs.len());
        for entry in self.pipeline.drain(..) {
            if let Some(pos) = augs.iter().position(|s| s.name == entry.step.name) {
                let mut step = augs.remove(pos);
                step.parameters = keep_values(step.parameters, entry.step.parameters);
                pipeline.push(PipelineEntry {
                    active: entry.active,
                    step,
                });
            }
        }
        pipeline.extend(augs.into_iter().map(|step| PipelineEntry {
            active: false,
            step,
        }));
        self.pipeline = pipeline;
    }
    pub fn active_steps(&self) -> impl Iterator<Item = &AugmentationStep> {
        self.pipeline.iter().filter(|e| e.active).map(|e| &e.step)
    }
    /// Swaps the entry at `idx` with its predecessor.
    pub fn move_up(&mut self, idx: usize) {
        if idx > 0 && idx < self.pipeline.len() {
            self.pipeline.swap(idx - 1, idx);
        }
    }
    /// Swaps the entry at `idx` with its successor.
    pub fn move_down(&mut self, idx: usize) {
        if idx + 1 < self.pipeline.len() {
            self.pipeline.swap(idx, idx + 1);
        }
    }
}

#[derive(Serialize)]
struct InputAugmentationData<'a> {
    // base64 encoded png
    image: String,
    annotations: WandAnnotationsInput<'a>,
    pipeline: Vec<&'a AugmentationStep>,
    seed: Option<u64>,
}

#[derive(Deserialize)]
struct OutputAugmentationData {
    // base64 encoded png
    image: String,
    bbox: Option<InstanceAnnotations<GeoFig>>,
    brush: Option<InstanceAnnotations<Canvas>>,
    attributes: Option<ParamMapUntagged>,
    server_response: Option<ServerResponse>,
}

/// Augmented image with its annotations and the colors of their labels.
pub struct AugmentationResult {
    pub image: DynamicImage,
    pub bbox: Option<(InstanceAnnotations<GeoFig>, Vec<[u8; 3]>)>,
    pub brush: Option<(InstanceAnnotations<Canvas>, Vec<[u8; 3]>)>,
    pub attributes: Option<ParamMapUntagged>,
    pub msg: Option<String>,
    pub seed: u64,
    pub file_label: String,
}

/// The label info is also needed without annotations, since the server might return new ones.
struct ToolAnnos<T> {
    annos: Option<InstanceAnnotations<T>>,
    labelinfo: LabelInfo,
}
impl<T: InstanceAnnotate> ToolAnnos<T> {
    fn as_input(&self) -> Option<AnnosWithInfo<'_, T>> {
        self.annos.as_ref().map(|annos| AnnosWithInfo {
            annos,
            labelinfo: &self.labelinfo,
        })
    }
    fn add_colors(
        &self,
        augmented: Option<InstanceAnnotations<T>>,
    ) -> Option<(InstanceAnnotations<T>, Vec<[u8; 3]>)> {
        augmented.map(|annos| (annos, self.labelinfo.colors().clone()))
    }
}

/// Annotations of the current image, owned to be sent from a background thread.
struct CurrentAnnos {
    bbox: ToolAnnos<GeoFig>,
    brush: ToolAnnos<Canvas>,
    attributes: Option<ParamMap>,
}
impl CurrentAnnos {
    fn from_data(data: &DataRaw) -> Self {
        let tdm = &data.tools_data_map;
        let path = data.meta_data.file_path_relative();
        macro_rules! collect {
            ($name:expr, $access:ident) => {
                ToolAnnos {
                    annos: path
                        .and_then(|p| get_annos_from_tdm!($name, tdm, p, $access))
                        .cloned(),
                    labelinfo: get_labelinfo_from_tdm!($name, tdm, $access)
                        .cloned()
                        .unwrap_or_default(),
                }
            };
        }
        Self {
            bbox: collect!(BBOX_NAME, bbox),
            brush: collect!(BRUSH_NAME, brush),
            attributes: path
                .and_then(|p| get_annos_from_tdm!(ATTRIBUTES_NAME, tdm, p, attributes))
                .cloned(),
        }
    }
    fn as_input(&self) -> WandAnnotationsInput<'_> {
        WandAnnotationsInput {
            bbox: self.bbox.as_input(),
            brush: self.brush.as_input(),
            attributes: self.attributes.as_ref(),
        }
    }
}

/// The configured url might point to one of the endpoints.
fn rest_data(cfg: &AugmentationCfg, endpoint: &str) -> RestData {
    let url = cfg.url.trim_end_matches('/');
    let url = url
        .strip_suffix(AUGMENTATIONS_ENDPOINT)
        .or_else(|| url.strip_suffix(AUGMENT_ENDPOINT))
        .unwrap_or(url);
    RestData::new(url.to_string(), None, cfg.timeout_s * 1000, endpoint)
}

fn encode_png_base64(im: &DynamicImage) -> RvResult<String> {
    let mut bytes = Vec::new();
    DynamicImage::ImageRgb8(im.to_rgb8())
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .map_err(to_rv)?;
    Ok(STANDARD.encode(bytes))
}

fn decode_base64_image(b64: &str) -> RvResult<DynamicImage> {
    let bytes = STANDARD.decode(b64).map_err(to_rv)?;
    image::load_from_memory(&bytes).map_err(to_rv)
}

fn augment(
    cfg: &AugmentationCfg,
    image: &DynamicImage,
    annos: &CurrentAnnos,
    pipeline: &[AugmentationStep],
    seed: u64,
) -> RvResult<OutputAugmentationData> {
    let input = InputAugmentationData {
        image: encode_png_base64(image)?,
        annotations: annos.as_input(),
        pipeline: pipeline.iter().collect(),
        seed: Some(seed),
    };
    rest_data(cfg, AUGMENT_ENDPOINT).post_json(&input)
}

fn poll<T>(rx: &mut Option<Receiver<RvResult<T>>>) -> Option<RvResult<T>> {
    let res = match rx.as_ref()?.try_recv() {
        Ok(res) => Some(res),
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => Some(Err(rverr!("augmentation channel disconnected"))),
    };
    *rx = None;
    res
}

/// Sends requests to the augmentation server in background threads.
#[derive(Default)]
pub struct AugmentationClient {
    offered_rx: Option<Receiver<RvResult<Vec<AugmentationStep>>>>,
    result_rx: Option<Receiver<RvResult<AugmentationResult>>>,
}
impl AugmentationClient {
    pub fn is_loading_offered(&self) -> bool {
        self.offered_rx.is_some()
    }
    pub fn is_augmenting(&self) -> bool {
        self.result_rx.is_some()
    }
    pub fn request_offered(&mut self, cfg: &AugmentationCfg) {
        if self.is_loading_offered() {
            tracing::warn!("cannot request augmentations, already loading");
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.offered_rx = Some(rx);
        let data = rest_data(cfg, AUGMENTATIONS_ENDPOINT);
        thread::spawn(move || {
            tracing::info!("requesting augmentations from {}", data.url);
            trace_ok_err(tx.send(data.get()));
        });
    }
    pub fn check_offered(&mut self) -> Option<RvResult<Vec<AugmentationStep>>> {
        poll(&mut self.offered_rx)
    }
    /// Sends the current image and its annotations through the active steps of the pipeline.
    pub fn augment(
        &mut self,
        cfg: &AugmentationCfg,
        data: &DataRaw,
        aug_data: &AugmentationData,
    ) -> RvResult<()> {
        if self.is_augmenting() {
            return Err(rverr!("augmentation already running"));
        }
        let file_label = data
            .meta_data
            .file_path_relative()
            .ok_or_else(|| rverr!("no image loaded to augment"))?
            .to_string();
        let pipeline = aug_data.active_steps().cloned().collect::<Vec<_>>();
        if pipeline.is_empty() {
            return Err(rverr!("no augmentation selected"));
        }
        let seed = if aug_data.fix_seed {
            aug_data.seed
        } else {
            u64::from(rand::random::<u32>())
        };
        let image = data.im_background().clone();
        let annos = CurrentAnnos::from_data(data);
        let cfg = cfg.clone();
        let (tx, rx) = mpsc::channel();
        self.result_rx = Some(rx);
        thread::spawn(move || {
            tracing::info!("augmenting {file_label} with seed {seed}");
            let res = augment(&cfg, &image, &annos, &pipeline, seed).and_then(|out| {
                Ok(AugmentationResult {
                    image: decode_base64_image(&out.image)?,
                    bbox: annos.bbox.add_colors(out.bbox),
                    brush: annos.brush.add_colors(out.brush),
                    attributes: out.attributes,
                    msg: out.server_response.map(|sr| sr.msg),
                    seed,
                    file_label,
                })
            });
            trace_ok_err(tx.send(res));
        });
        Ok(())
    }
    pub fn check_result(&mut self) -> Option<RvResult<AugmentationResult>> {
        poll(&mut self.result_rx)
    }
    pub fn cancel(&mut self) {
        self.result_rx = None;
        tracing::info!("augmentation cancelled, ignoring its result");
    }
}

#[cfg(test)]
use crate::{
    control::make_data,
    parameters::ParamVal,
    test_helpers::{start_resttestserver, wait_for_server_ready},
    tracing_setup::init_tracing_for_tests,
    types::ThumbIms,
    world::World,
};
#[cfg(test)]
use rvimage_domain::{BbF, BbI};
#[cfg(test)]
use std::path::Path;

#[cfg(test)]
fn step(name: &str, param: Option<(&str, ParamVal)>) -> AugmentationStep {
    let mut parameters = CategorizedParamMap::default();
    if let Some((n, v)) = param {
        parameters.insert("", n.to_string(), v).unwrap();
    }
    AugmentationStep {
        name: name.to_string(),
        description: String::new(),
        parameters,
    }
}

#[test]
fn test_update_from_server() {
    let mut data = AugmentationData::default();
    data.update_from_server(vec![
        step("a", None),
        step("b", Some(("f", ParamVal::Float(Some(1.0))))),
    ]);
    data.pipeline[1].active = true;
    data.pipeline[1]
        .step
        .parameters
        .insert("", "f".into(), ParamVal::Float(Some(2.0)))
        .unwrap();
    for (name, val) in [
        ("dropped", ParamVal::Bool(true)),
        ("typed", ParamVal::Int(Some(3))),
    ] {
        data.pipeline[1]
            .step
            .parameters
            .insert("cat", name.into(), val)
            .unwrap();
    }
    data.move_up(1);
    // server drops `a`, adds `c`, adds a parameter to `b`, removes `cat/dropped`, and changes
    // the type of `cat/typed`
    let mut b = step("b", Some(("f", ParamVal::Float(Some(1.0)))));
    b.parameters
        .insert("", "g".into(), ParamVal::Bool(true))
        .unwrap();
    b.parameters
        .insert("cat", "typed".into(), ParamVal::Float(Some(0.5)))
        .unwrap();
    data.update_from_server(vec![step("c", None), b]);

    let names = data
        .pipeline
        .iter()
        .map(|e| (e.step.name.as_str(), e.active))
        .collect::<Vec<_>>();
    assert_eq!(names, vec![("b", true), ("c", false)]);
    let params = &data.pipeline[0].step.parameters;
    assert_eq!(params.param("f"), Some(&ParamVal::Float(Some(2.0))));
    assert_eq!(params.param("g"), Some(&ParamVal::Bool(true)));
    let cat = params.get("cat").unwrap();
    assert_eq!(cat.param("dropped"), None);
    assert_eq!(cat.param("typed"), Some(&ParamVal::Float(Some(0.5))));
    assert_eq!(
        data.active_steps().map(|s| &s.name).collect::<Vec<_>>(),
        vec!["b"]
    );
}

#[test]
fn test_deserialize_step() {
    let json = r#"[{"name": "hflip", "description": "flips", "parameters": {}},
        {"name": "noise", "parameters": {"sigma": {"Float": 10.0}, "cat": {"on": {"Bool": true}}}}]"#;
    let steps: Vec<AugmentationStep> = serde_json::from_str(json).unwrap();
    assert_eq!(steps[0].description, "flips");
    assert_eq!(
        steps[1].parameters.param("sigma"),
        Some(&ParamVal::Float(Some(10.0)))
    );
    assert_eq!(
        steps[1].parameters.get("cat").and_then(|c| c.param("on")),
        Some(&ParamVal::Bool(true))
    );
    // sent back as received
    let roundtrip: serde_json::Value = serde_json::to_value(&steps[1]).unwrap();
    assert_eq!(roundtrip["parameters"]["cat"]["on"]["Bool"], true);
}

#[test]
fn test_keep_returned_annos_of_unannotated_image() {
    // only another image is annotated
    let tdm = make_data(Path::new("other.png"));
    let colors = get_labelinfo_from_tdm!(BBOX_NAME, tdm, bbox)
        .unwrap()
        .colors()
        .clone();
    let world = World::from_real_im(
        DynamicImage::new_rgb8(10, 10),
        ThumbIms::default(),
        tdm,
        None,
        Some("im.png".into()),
        Path::new(""),
        Some(0),
    );
    let annos = CurrentAnnos::from_data(&world.data);
    assert!(annos.as_input().bbox.is_none());
    assert!(annos.as_input().brush.is_none());

    let bbox = InstanceAnnotations::from_elts_cats(
        vec![GeoFig::BB(BbF::from_arr(&[2.0, 3.0, 5.0, 4.0]))],
        vec![0],
    );
    assert_eq!(
        annos.bbox.add_colors(Some(bbox.clone())),
        Some((bbox, colors))
    );
    let brush = InstanceAnnotations::from_elts_cats(
        vec![Canvas::from_box(BbI::from_arr(&[5, 6, 3, 4]), 1.0)],
        vec![0],
    );
    assert_eq!(
        annos.brush.add_colors(Some(brush.clone())).map(|(b, _)| b),
        Some(brush)
    );
    assert!(annos.bbox.add_colors(None).is_none());
}

#[test]
fn test_testserver() {
    init_tracing_for_tests();
    let _server = start_resttestserver();
    wait_for_server_ready("http://127.0.0.1:8000");

    let cfg = AugmentationCfg {
        url: "http://127.0.0.1:8000/augment/".into(),
        timeout_s: 60,
    };
    let offered: Vec<AugmentationStep> = rest_data(&cfg, AUGMENTATIONS_ENDPOINT).get().unwrap();
    let mut data = AugmentationData::default();
    data.update_from_server(offered);
    let names = data
        .pipeline
        .iter()
        .map(|e| e.step.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, vec!["hflip", "brightness", "noise"]);
    data.pipeline[0].active = true;
    data.pipeline[0]
        .step
        .parameters
        .insert("", "p".into(), ParamVal::Float(Some(1.0)))
        .unwrap();

    let mut im = image::RgbImage::new(30, 20);
    for y in 0..20 {
        for x in 0..10 {
            im.put_pixel(x, y, image::Rgb([100, 100, 100]));
        }
    }
    let mut canvas = Canvas::from_box(BbI::from_arr(&[5, 6, 3, 4]), 1.0);
    // only the left column of the canvas is set
    canvas.mask = (0..12).map(|i| u8::from(i % 3 == 0)).collect();
    let annos = CurrentAnnos {
        bbox: ToolAnnos {
            annos: Some(InstanceAnnotations::from_elts_cats(
                vec![GeoFig::BB(BbF::from_arr(&[2.0, 3.0, 5.0, 4.0]))],
                vec![0],
            )),
            labelinfo: LabelInfo::default(),
        },
        brush: ToolAnnos {
            annos: Some(InstanceAnnotations::from_elts_cats(vec![canvas], vec![0])),
            labelinfo: LabelInfo::default(),
        },
        attributes: None,
    };
    let steps = data.active_steps().cloned().collect::<Vec<_>>();
    let out = augment(&cfg, &DynamicImage::ImageRgb8(im), &annos, &steps, 1).unwrap();

    let augmented = decode_base64_image(&out.image).unwrap().to_rgb8();
    assert_eq!(augmented.dimensions(), (30, 20));
    assert_eq!(augmented.get_pixel(25, 0).0, [100, 100, 100]);
    assert_eq!(augmented.get_pixel(5, 0).0, [0, 0, 0]);
    assert_eq!(
        out.bbox.unwrap().elts(),
        &vec![GeoFig::BB(BbF::from_arr(&[23.0, 3.0, 5.0, 4.0]))]
    );
    let brush = out.brush.unwrap();
    let flipped = &brush.elts()[0];
    assert_eq!(flipped.bb, BbI::from_arr(&[22, 6, 3, 4]));
    assert_eq!(
        flipped.mask,
        (0..12).map(|i| u8::from(i % 3 == 2)).collect::<Vec<_>>()
    );
    assert_eq!(out.server_response.unwrap().msg, "hflip");
}
