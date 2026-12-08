mod data;
pub use data::{WandManyData, WandManyMessage};
use image::{DynamicImage, ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use std::io::Cursor;
use std::path::Path;

use reqwest::blocking::multipart;
use rvimage_domain::{Canvas, GeoFig, RvResult, ShapeI, to_rv};
use serde::{Deserialize, Serialize};

use crate::{
    InstanceAnnotate, ToolsDataMap,
    file_util::{self, PathPair},
    parameters::{CategorizedParamMap, ParamMap, ParamMapUntagged},
    rest_data::RestData,
    result::trace_ok_err,
    tools::{ATTRIBUTES_NAME, BBOX_NAME, BRUSH_NAME},
    tools_data::{AccessInstanceData, ExportAsCoco, LabelInfo, annotations::InstanceAnnotations},
    wand_util::serialize_or_default,
};

#[derive(Serialize, Clone)]
pub struct AnnosWithInfo<'a, T>
where
    T: InstanceAnnotate,
{
    pub annos: Vec<(&'a str, &'a InstanceAnnotations<T>)>,
    pub labelinfo: &'a LabelInfo,
}

type Attributes<'a> = Vec<(&'a str, &'a ParamMap)>;

#[derive(Serialize, Clone)]
pub struct WandManyAnnotationsInput<'a> {
    pub bbox: Option<AnnosWithInfo<'a, GeoFig>>,
    pub brush: Option<AnnosWithInfo<'a, Canvas>>,
    pub attributes: Option<Attributes<'a>>,
}

impl<'a> WandManyAnnotationsInput<'a> {
    /// Annotations and returned files are keyed like the annotation maps, i.e., relative to the
    /// project folder for local files inside it.
    pub fn from_tdm(
        tools_data_map: &'a ToolsDataMap,
        files: &'a [PathPair],
        folders_to_exclude: &'a [String],
        mut selected_file_idx: Option<usize>,
    ) -> (Self, Vec<&'a str>, Option<usize>) {
        let mut sfidx_reduction_count = 0;
        let files_wo_excluded_folders = files
            .iter()
            .enumerate()
            .filter(|(idx, f)| {
                !folders_to_exclude.iter().any(|excluded| {
                    let is_in_excluded = Path::new(f.path_absolute())
                        .ancestors()
                        .any(|a| a.ends_with(excluded));
                    if is_in_excluded && Some(*idx) < selected_file_idx {
                        sfidx_reduction_count += 1;
                    } else if is_in_excluded && Some(*idx) == selected_file_idx {
                        selected_file_idx = None;
                    }
                    is_in_excluded
                })
            })
            .map(|(_, f)| f)
            .collect::<Vec<_>>();
        let selected_file_idx =
            selected_file_idx.map(|sfidx| sfidx.saturating_sub(sfidx_reduction_count));
        macro_rules! collect {
            ($tool_name:expr, $T:ty, $access:ident) => {
                tools_data_map
                    .get_specifics($tool_name)
                    .and_then(|s| {
                        s.$access()
                            .map(|bb| (bb.annotations_map(), bb.label_info()))
                            .ok()
                    })
                    .map(|(am, li)| {
                        (
                            files_wo_excluded_folders
                                .iter()
                                .flat_map(|f| {
                                    am.get(f.path_relative())
                                        .map(|(annos, _)| (f.path_relative(), annos))
                                })
                                .collect::<Vec<(&str, &InstanceAnnotations<$T>)>>(),
                            li,
                        )
                    })
                    .map(|(annos, labelinfo)| AnnosWithInfo { annos, labelinfo })
            };
        }

        let bbox = collect!(BBOX_NAME, GeoFig, bbox);
        let brush = collect!(BRUSH_NAME, Canvas, brush);

        let attributes = tools_data_map.get_specifics(ATTRIBUTES_NAME).and_then(|s| {
            s.attributes()
                .map(|at| {
                    files_wo_excluded_folders
                        .iter()
                        .flat_map(|f| {
                            at.annotations_map
                                .get(f.path_relative())
                                .map(|(params, _)| (f.path_relative(), params))
                        })
                        .collect::<Attributes>()
                })
                .ok()
        });
        (
            Self {
                bbox,
                brush,
                attributes,
            },
            files_wo_excluded_folders
                .iter()
                .map(|f| f.path_relative())
                .collect(),
            selected_file_idx,
        )
    }
}

pub type BboxOutput = Option<Vec<(String, (InstanceAnnotations<GeoFig>, ShapeI))>>;
pub type BrushOutput = Option<Vec<(String, (InstanceAnnotations<Canvas>, ShapeI))>>;
pub type AttributesOutput = Option<Vec<(String, (ParamMapUntagged, ShapeI))>>;

#[derive(Serialize, Deserialize, Debug, Default, Clone)]
pub struct ServerResponse {
    pub msg: String,
    pub artifact_link: Option<String>,
}
#[derive(Serialize, Deserialize, Debug, Default, Clone)]
pub struct WandManyOutput {
    pub bbox: BboxOutput,
    pub brush: BrushOutput,
    pub new_bbox_labels: Option<LabelInfo>,
    pub new_brush_labels: Option<LabelInfo>,
    pub attributes: AttributesOutput,
    pub server_response: Option<ServerResponse>,
}
impl WandManyOutput {
    /// Server may return relative keys or absolute paths, the latter are mapped to keys relative to `prj_path`.
    pub fn resolve_into_tdm(
        self,
        tools_data_map: &mut ToolsDataMap,
        prj_path: &Path,
    ) -> RvResult<Option<ServerResponse>> {
        let to_key = |filename| file_util::tf_to_annomap_key(filename, Some(prj_path));
        if let Some(info) = self.new_bbox_labels
            && let Some(s) = tools_data_map.get_specifics_mut(BBOX_NAME)
            && let Some(bbox_data) = trace_ok_err(s.bbox_mut())
        {
            bbox_data.set_labelinfo(info);
        }
        if let Some(wand_out_bbox) = self.bbox
            && let Some(s) = tools_data_map.get_specifics_mut(BBOX_NAME)
            && let Some(bbox_data) = trace_ok_err(s.bbox_mut())
        {
            for (filename, annos) in wand_out_bbox {
                tracing::info!("replacing bbox annotations for {filename} with wand output");
                bbox_data.annotations_map.insert(to_key(filename), annos);
            }
        }
        if let Some(info) = self.new_brush_labels
            && let Some(s) = tools_data_map.get_specifics_mut(BRUSH_NAME)
            && let Some(brush_data) = trace_ok_err(s.brush_mut())
        {
            brush_data.set_labelinfo(info);
        }
        if let Some(wand_out_brush) = self.brush
            && let Some(s) = tools_data_map.get_specifics_mut(BRUSH_NAME)
            && let Some(brush_data) = trace_ok_err(s.brush_mut())
        {
            for (filename, annos) in wand_out_brush {
                tracing::info!("replacing brush annotations for {filename} with wand output");
                brush_data.annotations_map.insert(to_key(filename), annos);
            }
        }
        if let Some(wand_out_attributes) = self.attributes
            && let Some(s) = tools_data_map.get_specifics_mut(ATTRIBUTES_NAME)
            && let Some(attributes_data) = trace_ok_err(s.attributes_mut())
        {
            for (filename, (attributes_of_file, shape)) in wand_out_attributes {
                attributes_data.annotations_map.insert(
                    to_key(filename),
                    (ParamMap::from(attributes_of_file), shape),
                );
            }
        }
        Ok(self.server_response)
    }
}

pub struct ImageDataWand<'a> {
    pub image: Option<DynamicImage>,
    pub files: &'a [&'a str],
    pub selected_file_idx: Option<usize>,
    /// Joining it with a file yields the absolute path, `None` for remote connections.
    pub base_folder: Option<&'a str>,
}

pub trait WandMany {
    /// Predictions for the whole project
    ///
    /// # Arguments
    ///
    /// * annotations_input: all annotations for all images
    /// * parameters: parameters grouped by category that can be defined in the UI and might be
    ///   necessary for the predictor
    ///
    fn predict<'a>(
        &self,
        prj_name: &'a str,
        annotations_input: WandManyAnnotationsInput<'a>,
        data: ImageDataWand<'a>,
        communication: &[WandManyMessage],
        parameters: Option<&CategorizedParamMap>,
    ) -> RvResult<WandManyOutput>;
}

#[derive(Serialize)]
struct RestWandQueryParams {
    prj_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    selected_file_idx: Option<usize>,
}

const PREDICT_MANY_ENDPOINT: &str = "predict_many";
const PARAMETERS_ENDPOINT: &str = "parameters";

pub struct RestWandMany {
    data: RestData,
}
impl RestWandMany {
    pub fn new(url: String, authorization: Option<&str>, timeout_s: usize) -> Self {
        Self {
            data: RestData::new(url, authorization, timeout_s * 1000, PREDICT_MANY_ENDPOINT),
        }
    }
    pub fn add_headers(&mut self, s: &str) {
        self.data.add_headers(s);
    }
}

/// Requests the parameters a wand-many server expects from its `parameters` endpoint.
/// The headers of the command are added to `authorization` like for predictions.
pub fn request_parameters(
    url: &str,
    authorization: Option<&str>,
    cmd_headers: Option<&str>,
    timeout_s: usize,
) -> RvResult<CategorizedParamMap> {
    // the configured url might point to the prediction endpoint
    let url = url.trim_end_matches('/');
    let url = url.strip_suffix(PREDICT_MANY_ENDPOINT).unwrap_or(url);
    let mut data = RestData::new(
        url.to_string(),
        authorization,
        timeout_s * 1000,
        PARAMETERS_ENDPOINT,
    );
    if let Some(cmd_headers) = cmd_headers {
        data.add_headers(cmd_headers);
    }
    data.get()
}

impl WandMany for RestWandMany {
    fn predict<'a>(
        &self,
        prj_name: &'a str,
        annos_input: WandManyAnnotationsInput<'a>,
        data: ImageDataWand<'a>,
        communication: &[WandManyMessage],
        parameters: Option<&CategorizedParamMap>,
    ) -> RvResult<WandManyOutput> {
        let annos_json_str = serde_json::to_string(&annos_input).map_err(to_rv)?;
        let param_json_str = serialize_or_default(parameters)?;
        let files_json_str = serde_json::to_string(&data.files).map_err(to_rv)?;
        let communication_json_str = serde_json::to_string(communication).map_err(to_rv)?;
        let query_params = RestWandQueryParams {
            prj_name: prj_name.to_string(),
            selected_file_idx: data.selected_file_idx,
        };
        let image_bytes = if let Some(im) = data.image {
            let rgb_image = im.to_rgb8();
            let (width, height) = rgb_image.dimensions();
            let mut image_bytes = Vec::new();
            let cursor = Cursor::new(&mut image_bytes);

            let encoder = PngEncoder::new(cursor);
            encoder
                .write_image(&rgb_image, width, height, ExtendedColorType::Rgb8)
                .map_err(to_rv)?;
            Some(image_bytes)
        } else {
            None
        };
        let form =
            multipart::Form::new().part("input_annotations", multipart::Part::text(annos_json_str));
        let form = if let Some(image_bytes) = image_bytes {
            let filename = data
                .selected_file_idx
                .and_then(|idx| data.files.get(idx))
                .map_or_else(|| "tmpfile.png".to_string(), |f| f.to_string());
            form.part(
                "image",
                multipart::Part::bytes(image_bytes).file_name(filename),
            )
        } else {
            form
        };

        let form = form
            .part("files", multipart::Part::text(files_json_str))
            .part(
                "communication",
                multipart::Part::text(communication_json_str),
            )
            .part("parameters", multipart::Part::text(param_json_str));
        let form = if let Some(base_folder) = data.base_folder {
            form.part(
                "base_folder",
                multipart::Part::text(base_folder.to_string()),
            )
        } else {
            form
        };
        self.data.send(form, Some(&query_params))
    }
}

#[cfg(test)]
use crate::{
    defer,
    parameters::ParamVal,
    test_helpers::{start_resttestserver, wait_for_server_ready},
};
#[cfg(test)]
use rvimage_domain::{BbF, BbI};

#[test]
fn test_from_tdm_keys() {
    let tf = crate::test_helpers::get_test_folder();
    // the flower project is used by a parallel test that copies it to the same tmp file
    let prj_path = tf.join("import-test-src-treelabel.json");
    let mut tdm = crate::test_helpers::prj_load(file_util::path_to_str(&prj_path).unwrap());
    let rel_key = "imgs/tree.jpg";
    let am = &mut tdm
        .get_mut(BBOX_NAME)
        .unwrap()
        .specifics
        .bbox_mut()
        .unwrap()
        .annotations_map;
    let annos = am.get("/Users/b/Desktop/tmp/tree.jpg").unwrap().clone();
    am.insert(rel_key.to_string(), annos.clone());
    let abs = file_util::path_to_str(&tf.join(rel_key))
        .unwrap()
        .replace('\\', "/");
    let files = [PathPair::new(abs.clone(), &prj_path)];
    assert_eq!(files[0].path_relative(), rel_key);

    let (input, files_out, _) = WandManyAnnotationsInput::from_tdm(&tdm, &files, &[], None);
    assert_eq!(files_out, vec![rel_key]);
    let bbox_keys = input
        .bbox
        .map(|b| b.annos.iter().map(|(k, _)| *k).collect::<Vec<_>>());
    assert_eq!(bbox_keys, Some(vec![rel_key]));
    assert!(
        input
            .attributes
            .is_none_or(|a| a.iter().all(|(k, _)| *k == rel_key))
    );

    // servers may answer with absolute paths
    let output = WandManyOutput {
        bbox: Some(vec![(abs.clone(), annos)]),
        ..Default::default()
    };
    output.resolve_into_tdm(&mut tdm, &prj_path).unwrap();
    let am = &tdm[BBOX_NAME].specifics.bbox().unwrap().annotations_map;
    assert!(am.contains_key(rel_key));
    assert!(!am.contains_key(&abs));
}

#[test]
fn test_testserver() {
    let (_, mut child) = start_resttestserver();
    defer!(|| child.kill().expect("Failed to kill the server"));
    let url = "http://127.0.0.1:8000/";
    wait_for_server_ready(url);
    let w = RestWandMany::new(url.into(), None, 60000);
    let bbox_annos = InstanceAnnotations::from_elts_cats(
        vec![GeoFig::BB(BbF::from_arr(&[0.0, 0.0, 5.0, 5.0]))],
        vec![1],
    );
    let c = Canvas::from_box(BbI::from_arr(&[11, 11, 5, 5]), 1.0);
    let brush_annos = InstanceAnnotations::from_elts_cats(vec![c], vec![1]);
    let mut labelinfo_bbox = LabelInfo::default();
    labelinfo_bbox.push("bb1".to_string(), None, None).unwrap();
    let bbox_dummy = AnnosWithInfo {
        annos: vec![("file1.png", &bbox_annos)],
        labelinfo: &labelinfo_bbox,
    };
    let mut labelinfo_brush = LabelInfo::default();
    labelinfo_brush
        .push("brush1".to_string(), None, None)
        .unwrap();
    let brush_dummy = AnnosWithInfo {
        annos: vec![("file1.png", &brush_annos)],
        labelinfo: &labelinfo_brush,
    };
    let pm = ParamMap::from([("param_name".to_string(), ParamVal::from(1))]);
    let attributes = vec![("filename", &pm)];
    let annos = WandManyAnnotationsInput {
        bbox: Some(bbox_dummy),
        brush: Some(brush_dummy),
        attributes: Some(attributes),
    };
    let mut param_map = CategorizedParamMap::default();
    let mut insert = |path: &str, name: &str, val: ParamVal| {
        param_map.insert(path, name.to_string(), val).unwrap();
    };
    insert("", "a", ParamVal::from(42));
    // same name in another category
    insert("cat", "a", ParamVal::from(7));
    insert("cat", "c", ParamVal::from(true));
    insert("cat", "d", ParamVal::from("thestr".to_string()));
    insert("cat/sub", "e", ParamVal::from(1.5));
    let output = w
        .predict(
            "dummy",
            annos.clone(),
            ImageDataWand {
                image: None,
                files: &[],
                selected_file_idx: None,
                base_folder: None,
            },
            &[],
            Some(&param_map),
        )
        .unwrap();

    let annos2 = annos.clone();
    let mut tdm = ToolsDataMap::new();
    output
        .clone()
        .resolve_into_tdm(&mut tdm, Path::new(""))
        .unwrap();
    assert_eq!(
        annos.bbox.as_ref().unwrap().labelinfo,
        &output.new_bbox_labels.unwrap()
    );
    assert_eq!(
        annos.brush.unwrap().labelinfo,
        &output.new_brush_labels.unwrap()
    );
    assert_eq!(
        "method_description",
        output.server_response.as_ref().unwrap().msg
    );
    assert_eq!(
        "some_link",
        output.server_response.unwrap().artifact_link.unwrap()
    );
    println!("attributes {:?}", output.attributes);
    assert_eq!(
        tdm[BBOX_NAME].specifics.bbox().unwrap().label_info,
        labelinfo_bbox
    );
    assert_eq!(
        tdm[BRUSH_NAME].specifics.brush().unwrap().label_info,
        labelinfo_brush
    );
    w.predict(
        "dummy",
        annos2,
        ImageDataWand {
            image: Some(DynamicImage::new_rgb8(10, 10)),
            files: &["f1.png"],
            selected_file_idx: Some(0),
            base_folder: Some("/some/prj/folder"),
        },
        &[],
        Some(&param_map),
    )
    .unwrap();

    let server_params =
        request_parameters("http://127.0.0.1:8000/predict_many/", None, None, 60).unwrap();
    let mut reference = CategorizedParamMap::default();
    let mut insert = |path: &str, name: &str, val: ParamVal| {
        reference.insert(path, name.to_string(), val).unwrap();
    };
    insert("", "a", ParamVal::Int(None));
    insert("", "b", ParamVal::Str(String::new()));
    insert("cat", "a", ParamVal::Int(None));
    insert("cat", "c", ParamVal::Bool(false));
    insert("cat", "d", ParamVal::Str(String::new()));
    insert("cat/sub", "e", ParamVal::Float(None));
    assert_eq!(server_params, reference);
}
