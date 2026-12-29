use crate::augmentation::AugmentationData;
use crate::cfg::{Connection, ExportPath, ExportPathConnection, PyHttpReaderCfg, get_log_folder};
use crate::cmd_runner::{NO_ENV, run_cmd};
use crate::file_util::{
    self, DEFAULT_HOMEDIR, DEFAULT_PRJ_NAME, DEFAULT_PRJ_PATH, PathPair, SavedCfg, osstr_to_str,
};
use crate::history::{History, Record};
use crate::meta_data::{ConnectionData, MetaData, MetaDataFlags};
use crate::result::{trace_ok_err, trace_ok_warn};
use crate::sort_params::SortParams;
use crate::tools::{ATTRIBUTES_NAME, BBOX_NAME, BRUSH_NAME, rotate90};
use crate::tools_data::{ToolSpecifics, ToolsDataMap, coco_io::read_coco};
use crate::types::{ImageMeta, ImageMetaPair, ThumbIms};
use crate::util::version_label;
use crate::wand_many::{
    ImageDataWand, RestWandMany, WandMany, WandManyAnnotationsInput, WandManyData, WandManyOutput,
    request_parameters,
};
use crate::world::{DataRaw, World};
use crate::{
    cfg::Cfg,
    image_reader::ReaderFromCfg,
    parameters::CategorizedParamMap,
    threadpool::ThreadPool,
    types::AsyncResultImage,
    wand_util::{CmdServer, WandServer},
};
use crate::{defer_file_removal, measure_time};
use chrono::{DateTime, Utc};
use detail::{create_lock_file, lock_file_path, read_user_from_lockfile};
use image::imageops::FilterType;
use image::{DynamicImage, ImageBuffer};
use rvimage_domain::{RvError, RvResult, rverr, to_rv};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt::{Debug, Display};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use std::{fs, mem};
use zip::write::ExtendedFileOptions;
mod filter;
pub mod paths_navigator;
use crate::image_reader::LoadImageForGui;
use paths_navigator::PathsNavigator;
use walkdir::WalkDir;

mod detail {
    use std::{
        mem,
        path::{Path, PathBuf},
    };

    use image::{DynamicImage, GenericImage};
    use imageproc::drawing::Canvas;
    use serde::{Deserialize, Serialize, Serializer};

    use crate::{
        augmentation::AugmentationData,
        cfg::{Cfg, CfgPrj},
        control::SavePrjData,
        defer_file_removal,
        file_util::{self, DEFAULT_HOMEDIR, SavedCfg, tf_to_annomap_key},
        result::trace_ok_err,
        tools::{ATTRIBUTES_NAME, BBOX_NAME, BRUSH_NAME, ROT90_NAME, add_tools_initial_data},
        tools_data::{ToolsDataMap, merge},
        toolsdata_by_name,
        util::version_label,
        wand_many::WandManyData,
        world::World,
    };
    use rvimage_domain::ShapeI;
    use rvimage_domain::{result::RvResult, to_rv};

    use super::UserPrjOpened;

    pub fn serialize_opened_folder<S>(
        folder: &Option<String>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let cfg = trace_ok_err(Cfg::read(&DEFAULT_HOMEDIR));
        let prj_path = cfg.as_ref().map(|cfg| cfg.current_prj_path());
        let folder = folder
            .clone()
            .map(|folder| tf_to_annomap_key(folder, prj_path));
        folder.serialize(serializer)
    }
    pub fn deserialize_opened_folder<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let cfg = trace_ok_err(Cfg::read(&DEFAULT_HOMEDIR));
        let prj_path = cfg.as_ref().map(|cfg| cfg.current_prj_path());
        let folder: Option<String> = Option::deserialize(deserializer)?;

        Ok(folder.map(|p| tf_to_annomap_key(p, prj_path)))
    }

    pub(super) fn lock_file_path(prj_file_path: &Path) -> RvResult<PathBuf> {
        let stem = file_util::osstr_to_str(prj_file_path.file_stem()).map_err(to_rv)?;
        Ok(prj_file_path.with_file_name(format!(".{stem}_lock.json")))
    }
    pub(super) fn create_lock_file(prj_file_path: &Path) -> RvResult<()> {
        let lock_file = lock_file_path(prj_file_path)?;
        tracing::info!("creating lock file {lock_file:?}");
        let upo = UserPrjOpened::new();
        file_util::save(&lock_file, upo)
    }
    pub(super) fn remove_lock_file(prj_file_path: &Path) -> RvResult<()> {
        let lock_file = lock_file_path(prj_file_path)?;
        if lock_file.exists() {
            tracing::info!("removing lock file {lock_file:?}");
            defer_file_removal!(&lock_file);
        }
        Ok(())
    }
    pub(super) fn read_user_from_lockfile(prj_file_path: &Path) -> RvResult<Option<UserPrjOpened>> {
        let lock_file = lock_file_path(prj_file_path)?;
        let lock_file_content = file_util::read_to_string(lock_file).ok();
        lock_file_content
            .map(|lfc| serde_json::from_str(&lfc).map_err(to_rv))
            .transpose()
    }

    pub(super) fn idx_change_check(
        file_selected_idx: Option<usize>,
        world_idx_pair: Option<(World, Option<usize>)>,
    ) -> Option<(World, Option<usize>)> {
        world_idx_pair.map(|(w, idx)| {
            if idx != file_selected_idx {
                (w, idx)
            } else {
                (w, None)
            }
        })
    }

    fn write<T>(
        tools_data_map: &ToolsDataMap,
        make_data: impl Fn(&ToolsDataMap) -> T,
        export_path: &Path,
    ) -> RvResult<()>
    where
        T: Serialize,
    {
        let tools_data_map = tools_data_map
            .iter()
            .map(|(k, v)| {
                let mut v = v.clone();
                v.menu_active = false;
                (k.clone(), v)
            })
            .collect::<ToolsDataMap>();
        let data = make_data(&tools_data_map);
        file_util::save(export_path, data)
    }

    pub fn save(
        opened_folder: Option<&str>,
        tools_data_map: &ToolsDataMap,
        prj_file_path: &Path,
        cfg: &Cfg,
        wand_many_data: &WandManyData,
        augmentation_data: &AugmentationData,
        filter_string: &str,
    ) -> RvResult<()> {
        // we need to write the cfg for correct prj-path mapping during serialization
        // of annotations
        trace_ok_err(cfg.write());
        let make_data = |tdm: &ToolsDataMap| SavePrjData {
            version: Some(version_label()),
            opened_folder: opened_folder.map(|of| of.to_string()),
            tools_data_map: tdm.clone(),
            cfg: SavedCfg::CfgPrj(cfg.prj.clone()),
            wand_many_data: Some(wand_many_data.clone()),
            augmentation_data: Some(augmentation_data.clone()),
            filter_string: Some(filter_string.to_string()),
        };
        tracing::info!("saved to {prj_file_path:?}");
        create_lock_file(prj_file_path)?;
        write(tools_data_map, make_data, prj_file_path)?;
        Ok(())
    }

    pub(super) fn draw_loading_dots(im: &mut DynamicImage, counter: u128) {
        let shape = ShapeI::from_im(im);
        let radius = 7u32;
        let centers = [
            (shape.w - 70, shape.h - 20),
            (shape.w - 50, shape.h - 20),
            (shape.w - 30, shape.h - 20),
        ];
        let off_center_dim = |c_idx: usize, counter_mod: usize, rgb: &[u8; 3]| {
            let mut res = *rgb;
            for val in res.iter_mut() {
                if counter_mod != c_idx {
                    *val = (*val as f32 * 0.7) as u8;
                }
            }
            res
        };
        for (c_idx, ctr) in centers.iter().enumerate() {
            for y in ctr.1.saturating_sub(radius)..ctr.1.saturating_add(radius) {
                for x in ctr.0.saturating_sub(radius)..ctr.0.saturating_add(radius) {
                    let ctr0_x = x.abs_diff(ctr.0);
                    let ctr1_y = y.abs_diff(ctr.1);
                    let ctr0_x_sq = ctr0_x.saturating_mul(ctr0_x);
                    let ctr1_y_sq = ctr1_y.saturating_mul(ctr1_y);
                    if ctr0_x_sq + ctr1_y_sq < radius.pow(2) {
                        let counter_mod = ((counter / 5) % 3) as usize;
                        let rgb = off_center_dim(c_idx, counter_mod, &[195u8, 255u8, 205u8]);
                        let mut pixel = im.get_pixel(x, y);
                        pixel.0 = [rgb[0], rgb[1], rgb[2], 255];
                        im.put_pixel(x, y, pixel);
                    }
                }
            }
        }
    }
    pub struct LoadedPrj {
        pub tdm: ToolsDataMap,
        pub opened_folder: Option<String>,
        pub cfg_prj: CfgPrj,
        pub wand_many_data: Option<WandManyData>,
        pub augmentation_data: Option<AugmentationData>,
        pub filter_string: Option<String>,
    }
    pub(super) fn load(file_path: &Path) -> RvResult<LoadedPrj> {
        let s = file_util::read_to_string(file_path)?;

        let save_data = serde_json::from_str::<SavePrjData>(s.as_str()).map_err(to_rv)?;
        let cfg_prj = match save_data.cfg {
            SavedCfg::CfgLegacy(cfg) => cfg.to_cfg().prj,
            SavedCfg::CfgPrj(cfg_prj) => cfg_prj,
        };
        Ok(LoadedPrj {
            tdm: add_tools_initial_data(save_data.tools_data_map),
            opened_folder: save_data.opened_folder,
            cfg_prj,
            wand_many_data: save_data.wand_many_data,
            augmentation_data: save_data.augmentation_data,
            filter_string: save_data.filter_string,
        })
    }

    #[derive(PartialEq)]
    enum FillResult {
        FilledCurWithLoaded,
        LoadedEmpty,
        BothNotEmpty,
        BothEmpty,
    }
    fn fill_empty_curtdm(
        tool: &str,
        cur_tdm: &mut ToolsDataMap,
        loaded_tdm: &mut ToolsDataMap,
    ) -> FillResult {
        if !cur_tdm.contains_key(tool) && loaded_tdm.contains_key(tool) {
            cur_tdm.insert(tool.to_string(), loaded_tdm[tool].clone());
            FillResult::FilledCurWithLoaded
        } else if !loaded_tdm.contains_key(tool) {
            FillResult::LoadedEmpty
        } else if cur_tdm.contains_key(tool) {
            FillResult::BothNotEmpty
        } else {
            FillResult::BothEmpty
        }
    }
    pub fn import_annos(cur_tdm: &mut ToolsDataMap, file_path: &Path) -> RvResult<()> {
        let mut loaded = load(file_path)?;

        if fill_empty_curtdm(BBOX_NAME, cur_tdm, &mut loaded.tdm) == FillResult::BothNotEmpty {
            let cur_bbox = toolsdata_by_name!(BBOX_NAME, bbox_mut, cur_tdm);
            let loaded_bbox = toolsdata_by_name!(BBOX_NAME, bbox_mut, loaded.tdm);
            let cur_annos = mem::take(&mut cur_bbox.annotations_map);
            let cur_li = mem::take(&mut cur_bbox.label_info);
            let loaded_annos = mem::take(&mut loaded_bbox.annotations_map);
            let loaded_li = mem::take(&mut loaded_bbox.label_info);
            let (merged_annos, merged_li) = merge(cur_annos, cur_li, loaded_annos, loaded_li);
            cur_bbox.annotations_map = merged_annos;
            cur_bbox.label_info = merged_li;
        }

        if fill_empty_curtdm(BRUSH_NAME, cur_tdm, &mut loaded.tdm) == FillResult::BothNotEmpty {
            let cur_brush = toolsdata_by_name!(BRUSH_NAME, brush_mut, cur_tdm);
            let loaded_brush = toolsdata_by_name!(BRUSH_NAME, brush_mut, loaded.tdm);
            let cur_annos = mem::take(&mut cur_brush.annotations_map);
            let cur_li = mem::take(&mut cur_brush.label_info);
            let loaded_annos = mem::take(&mut loaded_brush.annotations_map);
            let loaded_li = mem::take(&mut loaded_brush.label_info);
            let (merged_annos, merged_li) = merge(cur_annos, cur_li, loaded_annos, loaded_li);
            cur_brush.annotations_map = merged_annos;
            cur_brush.label_info = merged_li;
        }

        if fill_empty_curtdm(ROT90_NAME, cur_tdm, &mut loaded.tdm) == FillResult::BothNotEmpty {
            let cur_rot90 = toolsdata_by_name!(ROT90_NAME, rot90_mut, cur_tdm);
            let loaded_rot90 = toolsdata_by_name!(ROT90_NAME, rot90_mut, loaded.tdm);
            *cur_rot90 = mem::take(cur_rot90).merge(mem::take(loaded_rot90));
        }

        if fill_empty_curtdm(ATTRIBUTES_NAME, cur_tdm, &mut loaded.tdm) == FillResult::BothNotEmpty
        {
            let cur_attr = toolsdata_by_name!(ATTRIBUTES_NAME, attributes_mut, cur_tdm);
            let loaded_attr = toolsdata_by_name!(ATTRIBUTES_NAME, attributes_mut, loaded.tdm);
            *cur_attr = mem::take(cur_attr).merge(mem::take(loaded_attr));
        }
        Ok(())
    }
}
const LOAD_ACTOR_NAME: &str = "Load";

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub struct UserPrjOpened {
    time: DateTime<Utc>,
    username: String,
    realname: String,
}
impl UserPrjOpened {
    pub fn new() -> Self {
        const UNKNOWN: &str = "Unknown";
        UserPrjOpened {
            time: Utc::now(),
            username: trace_ok_err(whoami::username()).unwrap_or(UNKNOWN.into()),
            realname: trace_ok_err(whoami::realname()).unwrap_or(UNKNOWN.into()),
        }
    }
}
impl Display for UserPrjOpened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = format!(
            "{}-{}_{}",
            self.username,
            self.realname,
            self.time.format("%y%m%d-%H%M%S")
        );
        f.write_str(&s)
    }
}
impl Default for UserPrjOpened {
    fn default() -> Self {
        Self::new()
    }
}
#[derive(Deserialize, Serialize, Debug, Clone)]
pub struct SavePrjData {
    pub version: Option<String>,
    #[serde(serialize_with = "detail::serialize_opened_folder")]
    #[serde(deserialize_with = "detail::deserialize_opened_folder")]
    pub opened_folder: Option<String>,
    pub tools_data_map: ToolsDataMap,
    pub cfg: SavedCfg,
    #[serde(default)]
    pub wand_many_data: Option<WandManyData>,
    #[serde(default)]
    pub augmentation_data: Option<AugmentationData>,
    #[serde(default)]
    pub filter_string: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub enum Info {
    Error(String),
    Warning(String),
    #[default]
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PrjSettingImportSection {
    #[default]
    All,
    Connection,
    WandServer,
}
#[derive(Default)]
pub struct ControlFlags {
    pub undo_redo_load: bool,
    pub is_loading_screen_active: bool,
}

// Project data to be serialized except cfg and tools data.
#[derive(Default)]
pub struct PrjData {
    pub opened_folder: Option<PathPair>,
    pub wand_many: WandManyData,
    pub augmentation: AugmentationData,
    pub filter_buffer: String,
}

struct Upload {
    progress: f32,
    progress_rx: Receiver<f32>,
    job_id: u128,
}

#[derive(Default)]
pub struct Control {
    pub data: PrjData,
    pub reader: Option<ReaderFromCfg>,
    pub info: Info,
    pub paths_navigator: PathsNavigator,
    tp: ThreadPool<RvResult<ReaderFromCfg>>,
    tp_upload: ThreadPool<RvResult<()>>,
    last_open_folder_job_id: Option<u128>,
    pub cfg: Cfg,
    pub file_loaded: Option<usize>,
    pub file_selected_idx: Option<usize>,
    pub file_info_selected: Option<String>,
    flags: ControlFlags,
    pub loading_screen_animation_counter: u128,
    pub log_export_path: Option<PathBuf>,
    save_handle: Option<JoinHandle<()>>,
    thumbnail_cache: HashMap<String, DynamicImage>,
    wand_server: Option<CmdServer>,
    wand_many_rx: Option<mpsc::Receiver<WandManyOutput>>,
    // received parameters and whether to merge them into the current ones
    wand_many_params_rx: Option<(mpsc::Receiver<RvResult<CategorizedParamMap>>, bool)>,
    upload_progress: Option<Upload>,
}

impl Control {
    pub fn upload_progress(&mut self) -> RvResult<Option<f32>> {
        if let Some(up) = self.upload_progress.as_mut() {
            let r = self.tp_upload.result(up.job_id);
            if let Some(Ok(_)) = r {
                self.upload_progress = None;
                Ok(None)
            } else if let Some(Err(e)) = r {
                self.upload_progress = None;
                Err(rverr!("upload failed due to '{:#?}'", e))
            } else {
                while let Ok(val) = up.progress_rx.try_recv() {
                    up.progress = val;
                }
                Ok(Some(up.progress))
            }
        } else {
            Ok(None)
        }
    }
    pub fn upload_terminate(&mut self) {
        tracing::info!("upload cancelled");
        self.upload_progress = None;
    }
    pub fn upload(&mut self, files_and_targets: &[(PathBuf, String)]) -> RvResult<()> {
        if files_and_targets.is_empty() {
            Err(rverr!("No files to upload given."))
        } else if self.upload_progress.is_none()
            && let Some(r) = self.reader.as_ref()
        {
            tracing::info!(
                "triggering upload of {} file(s)...",
                files_and_targets.len()
            );

            let mut uploader = r.make_uploader();
            let files_and_targets = files_and_targets.to_vec();
            let (progress_tx, progress_rx) = mpsc::channel();
            let upload_func = move || {
                let n_files = files_and_targets.len();
                tracing::info!("starting upload of {n_files} file(s)...");
                let mut progress;
                for (i, (sf, abs_target_folder)) in files_and_targets.iter().enumerate() {
                    let upload_res = uploader(sf, abs_target_folder);
                    if let Err(upload_res) = &upload_res {
                        tracing::error!("upload error {upload_res:?}");
                    }
                    upload_res?;
                    progress = (i + 1) as f32 / n_files as f32;
                    if (i + 1) % 100 == 0 {
                        tracing::info!("uploaded {} of {n_files} files...", i + 1);
                    }
                    progress_tx.send(progress).map_err(to_rv)?;
                }
                tracing::info!("upload of {n_files} images done");
                Ok(())
            };
            let job_id = self.tp_upload.apply(Box::new(upload_func))?;
            self.upload_progress = Some(Upload {
                progress: 0.0,
                progress_rx,
                job_id,
            });
            Ok(())
        } else {
            Err(rverr!("upload already running"))
        }
    }
    pub fn is_wandmany_running(&self) -> bool {
        self.wand_many_rx.is_some()
    }
    pub fn http_address(&self) -> String {
        self.cfg.http_address().to_string()
    }
    pub fn flags(&self) -> &ControlFlags {
        &self.flags
    }
    pub fn reload(&mut self, sort_params: Option<SortParams>) -> RvResult<()> {
        tracing::info!("reload");
        if let Some(reader) = &mut self.reader {
            reader.clear_cache()?;
        }
        if let Some(sort_params) = sort_params {
            self.cfg.prj.sort_params = sort_params;
        }
        let label_selected = self.file_selected_idx.and_then(|idx| {
            self.paths_navigator.len_filtered().and_then(|len_f| {
                if idx < len_f {
                    Some(self.file_label(idx).to_string())
                } else {
                    None
                }
            })
        });
        self.load_opened_folder_content(self.cfg.prj.sort_params)?;
        if let Some(label_selected) = label_selected {
            self.paths_navigator
                .select_file_label(label_selected.as_str());
        } else {
            self.file_selected_idx = None;
        }
        Ok(())
    }

    pub fn replace_with_save(&mut self, input_prj_path: &Path) -> RvResult<ToolsDataMap> {
        tracing::info!("replacing annotations with save from {input_prj_path:?}");
        let cur_prj_path = self.cfg.current_prj_path().to_path_buf();
        if let (Some(ifp_parent), Some(cpp_parent)) =
            (input_prj_path.parent(), cur_prj_path.parent())
        {
            let loaded = if ifp_parent != cpp_parent {
                // we need projects to be in the same folder for the correct resolution of relative paths
                let copied_file_path = cpp_parent.join(
                    input_prj_path
                        .file_name()
                        .ok_or_else(|| rverr!("could not get filename to copy to"))?,
                );
                defer_file_removal!(&copied_file_path);
                trace_ok_err(fs::copy(input_prj_path, &copied_file_path));
                let loaded = detail::load(input_prj_path)?;
                loaded.tdm
            } else {
                // are in the same parent folder, i.e., we replace with the last manual save
                let loaded = detail::load(input_prj_path)?;
                loaded.tdm
            };
            self.set_current_prj_path(cur_prj_path)?;
            self.cfg.write()?;
            Ok(loaded)
        } else {
            Err(rverr!("{cur_prj_path:?} does not have a parent folder"))
        }
    }
    pub fn load(&mut self, prj_path: PathBuf) -> RvResult<ToolsDataMap> {
        tracing::info!("loading project from {prj_path:?}");
        self.thumbnail_cache.clear();

        // check if project is already opened by someone
        let lockusr = read_user_from_lockfile(&prj_path)?;
        if let Some(lockusr) = lockusr {
            let usr = UserPrjOpened::new();
            if usr.username != lockusr.username || usr.realname != lockusr.realname {
                let lock_file_path = lock_file_path(&prj_path)?;
                let err = rverr!(
                    "The project is opened by {} ({}). Delete {:?} to unlock.",
                    lockusr.username,
                    lockusr.realname,
                    lock_file_path
                );
                Err(err)
            } else {
                Ok(())
            }
        } else {
            Ok(())
        }?;

        // we need the project path before reading the annotations to map
        // their path correctly
        self.set_current_prj_path(prj_path.clone())?;
        self.cfg.write()?;
        let loaded = detail::load(&prj_path).inspect_err(|_| {
            self.cfg.unset_current_prj_path();
            trace_ok_err(self.cfg.write());
        })?;
        if let Some(of) = loaded.opened_folder {
            self.open_relative_folder(of)?;
        }
        self.cfg.prj = loaded.cfg_prj;
        // projects of older versions might not contain these, do not keep those of the previous project
        self.data.wand_many = loaded.wand_many_data.unwrap_or_default();
        self.data.augmentation = loaded.augmentation_data.unwrap_or_default();
        if let Some(filter_string) = loaded.filter_string {
            self.data.filter_buffer = filter_string;
        }
        // save cfg of loaded project
        trace_ok_err(self.cfg.write());
        Ok(loaded.tdm)
    }

    pub(crate) fn wait_for_save(&mut self) {
        if self.save_handle.is_some() {
            mem::take(&mut self.save_handle).map(|h| trace_ok_err(h.join().map_err(to_rv)));
        }
    }
    pub fn import_annos(&self, prj_path: &Path, tools_data_map: &mut ToolsDataMap) -> RvResult<()> {
        tracing::info!("importing annotations from {prj_path:?}");
        detail::import_annos(tools_data_map, prj_path)
    }
    pub fn show_settings(
        &self,
        prj_path: &Path,
        import_section: PrjSettingImportSection,
    ) -> String {
        let loaded = detail::load(prj_path).unwrap();
        let prj_cfg = loaded.cfg_prj;

        match import_section {
            PrjSettingImportSection::All => format!("{prj_cfg:#?}"),
            PrjSettingImportSection::Connection => match prj_cfg.connection {
                Connection::AzureBlob => format!("AzureBlob\n{:#?}", prj_cfg.azure_blob),
                Connection::PyHttp => format!("PyHttp\n{:#?}", prj_cfg.py_http_reader_cfg),
                Connection::Ssh => format!("Ssh\n{:#?}", prj_cfg.ssh),
                Connection::Local => "Local".to_string(),
            },
            PrjSettingImportSection::WandServer => format!("{:#?}", prj_cfg.wand_server),
        }
    }
    pub fn import_settings(
        &mut self,
        prj_path: &Path,
        import_section: PrjSettingImportSection,
    ) -> RvResult<()> {
        tracing::info!("importing settings from {prj_path:?}");
        let loaded = detail::load(prj_path)?;
        let prj_cfg = loaded.cfg_prj;

        match import_section {
            PrjSettingImportSection::All => {
                self.cfg.prj = prj_cfg;
            }
            PrjSettingImportSection::Connection => {
                self.cfg.prj.connection = prj_cfg.connection;
                self.cfg.prj.py_http_reader_cfg = prj_cfg.py_http_reader_cfg;
                #[cfg(feature = "azure_blob")]
                {
                    self.cfg.prj.azure_blob = prj_cfg.azure_blob;
                }
            }
            PrjSettingImportSection::WandServer => {
                self.cfg.prj.wand_server = prj_cfg.wand_server;
            }
        }

        Ok(())
    }
    pub fn import_both(
        &mut self,
        prj_path: &Path,
        tools_data_map: &mut ToolsDataMap,
    ) -> RvResult<()> {
        self.import_annos(prj_path, tools_data_map)?;
        self.import_settings(prj_path, PrjSettingImportSection::All)?;
        Ok(())
    }
    pub fn import_from_coco(
        &mut self,
        coco_path: &str,
        tools_data_map: &mut ToolsDataMap,
        connection: ExportPathConnection,
    ) -> RvResult<()> {
        tracing::info!("importing from coco {coco_path:?}");

        let meta_data = self.meta_data(None, None);
        let path = ExportPath {
            path: Path::new(coco_path).to_path_buf(),
            conn: connection,
        };
        let (bbox_tool_data, brush_tool_data) = read_coco(&meta_data, &path, None)?;
        let server_addresses = bbox_tool_data
            .annotations_map
            .keys()
            .chain(brush_tool_data.annotations_map.keys())
            .filter(|k| k.starts_with("http://"))
            .flat_map(|k| k.rsplitn(2, '/').last())
            .collect::<HashSet<_>>();
        if !server_addresses.is_empty() {
            self.cfg.prj.connection = Connection::PyHttp;

            let server_addresses = server_addresses
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>();
            self.cfg.prj.py_http_reader_cfg = Some(PyHttpReaderCfg { server_addresses });
        }
        let first_sa = server_addresses.iter().next().map(|s| s.to_string());
        if let Some(sa) = first_sa {
            self.open_relative_folder(sa.to_string())?;
        }

        tools_data_map.set_tools_specific_data(BRUSH_NAME, ToolSpecifics::Brush(brush_tool_data));
        tools_data_map.set_tools_specific_data(BBOX_NAME, ToolSpecifics::Bbox(bbox_tool_data));
        Ok(())
    }

    fn set_current_prj_path(&mut self, prj_path: PathBuf) -> RvResult<()> {
        trace_ok_warn(detail::create_lock_file(&prj_path));
        if prj_path != self.cfg.current_prj_path() {
            trace_ok_warn(detail::remove_lock_file(self.cfg.current_prj_path()));
        }
        self.cfg.set_current_prj_path(prj_path);
        Ok(())
    }

    pub fn save(
        &mut self,
        prj_path: PathBuf,
        tools_data_map: &ToolsDataMap,
        set_cur_prj: bool,
    ) -> RvResult<()> {
        tracing::info!("saving project to {prj_path:?}");
        let prj_path = if let Some(of) = self.opened_folder() {
            if DEFAULT_PRJ_PATH.as_os_str() == prj_path.as_os_str() {
                PathBuf::from(of.path_relative()).join(DEFAULT_PRJ_NAME)
            } else {
                prj_path.clone()
            }
        } else {
            prj_path.clone()
        };

        if set_cur_prj {
            self.set_current_prj_path(prj_path.clone())?;
            // update prj name in cfg
            trace_ok_err(self.cfg.write());
        }
        let opened_folder = self.opened_folder().cloned();
        let tdm = tools_data_map.clone();
        let cfg = self.cfg.clone();
        self.wait_for_save();
        let wand_many_data = self.data.wand_many.clone();
        let augmentation_data = self.data.augmentation.clone();
        let filter_string = self.data.filter_buffer.clone();
        let handle = thread::spawn(move || {
            trace_ok_err(detail::save(
                opened_folder.as_ref().map(|of| of.path_relative()),
                &tdm,
                prj_path.as_path(),
                &cfg,
                &wand_many_data,
                &augmentation_data,
                &filter_string,
            ));
        });
        self.save_handle = Some(handle);
        Ok(())
    }

    pub fn new() -> Self {
        let cfg = Cfg::read(&DEFAULT_HOMEDIR).unwrap_or_else(|e| {
            tracing::warn!("could not read cfg due to {e:?}, returning default");
            Cfg::default()
        });
        if cfg.current_prj_path().exists() {
            trace_ok_warn(detail::create_lock_file(cfg.current_prj_path()));
        }
        trace_ok_warn(create_lock_file(cfg.current_prj_path()));
        let mut tmp = Self::default();
        tmp.cfg = cfg;
        tmp
    }
    pub fn new_prj(&mut self) -> ToolsDataMap {
        let mut cfg = Cfg::read(&DEFAULT_HOMEDIR).unwrap_or_else(|e| {
            tracing::warn!("could not read cfg due to {e:?}, returning default");
            Cfg::default()
        });
        trace_ok_warn(detail::remove_lock_file(self.cfg.current_prj_path()));
        cfg.unset_current_prj_path();
        *self = Control::default();
        self.cfg = cfg;
        ToolsDataMap::new()
    }

    pub fn reader(&self) -> Option<&ReaderFromCfg> {
        self.reader.as_ref()
    }

    pub fn read_image(&mut self, file_label_selected_idx: usize) -> AsyncResultImage {
        let wrapped_image = self.reader.as_mut().and_then(|r| {
            self.paths_navigator.paths_selector().as_ref().map(|ps| {
                let ffp = ps.filtered_abs_file_paths();
                r.read_image(file_label_selected_idx, &ffp)
            })
        });
        match wrapped_image {
            None => Ok(None),
            Some(x) => Ok(x?),
        }
    }
    pub fn read_cached_image(&mut self, file_label_selected_idx: usize) -> AsyncResultImage {
        let wrapped_image = self.reader.as_mut().and_then(|r| {
            self.paths_navigator.paths_selector().as_ref().map(|ps| {
                let ffp = ps.filtered_abs_file_paths();
                r.read_cached_image(file_label_selected_idx, &ffp)
            })
        });
        match wrapped_image {
            None => Ok(None),
            Some(x) => Ok(x?),
        }
    }
    pub fn cache_all_filtered(&mut self) -> RvResult<Option<f32>> {
        if let (Some(ps), Some(r)) = (self.paths_navigator.paths_selector(), self.reader.as_mut()) {
            let mut n_cached = 0;
            for path in ps.filtered_abs_file_paths() {
                if r.cache_image(path)?.is_some() {
                    n_cached += 1;
                }
            }
            let amount = n_cached as f32 / ps.len_filtered() as f32;
            Ok(Some(amount))
        } else {
            Ok(None)
        }
    }

    fn make_reader(&mut self, cfg: Cfg) -> RvResult<()> {
        self.paths_navigator = PathsNavigator::new(None, SortParams::default())?;
        self.last_open_folder_job_id = Some(
            self.tp
                .apply(Box::new(move || ReaderFromCfg::from_cfg(cfg)))?,
        );
        Ok(())
    }

    pub fn remake_reader(&mut self) -> RvResult<()> {
        let cfg = self.cfg.clone();
        self.last_open_folder_job_id = Some(
            self.tp
                .apply(Box::new(move || ReaderFromCfg::from_cfg(cfg)))?,
        );
        Ok(())
    }

    pub fn start_wandserver(&mut self) -> RvResult<()> {
        let ws = &self.cfg.prj.wand_server;
        let mut wand_server = CmdServer::new(
            ws.src.clone(),
            ws.additional_files.clone(),
            ws.setup_cmd.clone(),
            ws.setup_args.clone(),
            ws.install_uv,
            ws.local_folder
                .clone()
                .unwrap_or(format!("{}/wand_server", self.cfg.home_folder())),
        );
        let cur_prj_path = self.cfg.current_prj_path();
        wand_server.start_server(cur_prj_path)?;
        self.wand_server = Some(wand_server);
        Ok(())
    }

    pub fn stop_wandserver(&mut self) -> RvResult<()> {
        if let Some(ws) = &mut self.wand_server {
            tracing::info!("stopping wandserver...");
            ws.stop_server()?;
            tracing::info!("... done!");
            Ok(())
        } else {
            Err(rverr!("Cannot stop wandserver, not running"))
        }
    }
    pub fn cleanup_wandserver(&mut self) -> RvResult<()> {
        if let Some(ws) = &mut self.wand_server {
            tracing::info!("cleaning up wandserver...");
            ws.cleanup_server()?;
            tracing::info!("... cleaning up done.");
            Ok(())
        } else {
            Err(rverr!("Cannot clean wandserver, not running"))
        }?;
        self.wand_server = None;
        Ok(())
    }

    pub fn submit_files_to_wand(
        &mut self,
        data_raw: &DataRaw,
        files: &[PathPair],
        selected_file_idx: Option<usize>,
        folders_to_exclude: &[String],
    ) {
        if self.is_wandmany_running() {
            tracing::warn!("cannot submit files to wand, already running");
        } else {
            let tdm = data_raw.tools_data_map.clone();
            let (tx, rx) = mpsc::channel();
            self.wand_many_rx = Some(rx);

            let url = self.cfg.prj.wand_many.url.clone();
            let headers = self.cfg.usr.wand_many_headers.clone();
            let headers_cmd = Some(self.cfg.prj.wand_many.headers_cmd.clone())
                .filter(|cmd| !cmd.trim().is_empty());
            let install_uv = self.cfg.prj.wand_many.install_uv;
            let prj_path = self.cfg.current_prj_path().to_path_buf();
            let base_folder = self.cfg.prj.connection.base_folder(&prj_path);
            let timeout = self.cfg.prj.wand_many.timeout_s;
            let files = files.to_vec();
            let folders_to_exclude = folders_to_exclude
                .iter()
                .map(|f| (*f).clone())
                .collect::<Vec<_>>();
            let prj_name = if !self.cfg.prj.wand_many.prj_name.is_empty() {
                self.cfg.prj.wand_many.prj_name.clone()
            } else {
                file_util::get_prj_name(
                    self.cfg.current_prj_path(),
                    self.opened_folder().map(|p| p.path_relative()),
                )
                .to_string()
            };
            let msgs = self.data.wand_many.messages.clone();
            let param_map = self.data.wand_many.param_map.clone();
            let im_background =
                if selected_file_idx.is_some() && self.data.wand_many.send_selected_image {
                    Some(data_raw.im_background().clone())
                } else {
                    None
                };
            thread::spawn(move || {
                let (input, files, selected_file_idx) = WandManyAnnotationsInput::from_tdm(
                    &tdm,
                    &files,
                    &folders_to_exclude,
                    selected_file_idx,
                );

                let mut wand_many = RestWandMany::new(url, headers.as_deref(), timeout);
                let output = match headers_cmd
                    .map(|cmd| run_cmd(&cmd, &[], &prj_path, install_uv, None, NO_ENV, None))
                    .transpose()
                {
                    Ok(cmd_headers) => {
                        if let Some(cmd_headers) = cmd_headers {
                            wand_many.add_headers(&cmd_headers);
                        }
                        tracing::info!("submitting files to wand...");
                        trace_ok_err(wand_many.predict(
                            &prj_name,
                            input,
                            ImageDataWand {
                                image: selected_file_idx.and(im_background),
                                files: &files,
                                selected_file_idx,
                                base_folder: base_folder.as_deref(),
                            },
                            &msgs,
                            Some(&param_map),
                        ))
                    }
                    Err(e) => {
                        tracing::error!("could not get headers from command: {e:?}");
                        None
                    }
                };
                if let Some(output) = output {
                    trace_ok_err(tx.send(output));
                } else {
                    tracing::error!(
                        "Processing files failed with wand failed. Prediction returned an error."
                    );
                    trace_ok_err(tx.send(WandManyOutput::default()));
                }
            });
            tracing::info!("... submission done!");
        }
    }
    pub fn check_wand_many_output(&mut self, tools_data_map: &mut ToolsDataMap) -> RvResult<bool> {
        if let Some(rx) = &self.wand_many_rx {
            match rx.try_recv() {
                Ok(output) => {
                    tracing::info!("received output from wand, applying to files...");
                    let server_response =
                        output.resolve_into_tdm(tools_data_map, self.cfg.current_prj_path())?;
                    tracing::info!("... applying done!");
                    self.wand_many_rx = None;
                    if let Some(al) = server_response
                        .as_ref()
                        .and_then(|sr| sr.artifact_link.as_ref())
                    {
                        let n_msgs = self.data.wand_many.messages.len();
                        self.data
                            .wand_many
                            .artifact_links
                            .push((n_msgs, al.clone()));
                        tracing::info!("received artifact link\n{al}");
                    }
                    if let Some(smsg) = server_response.map(|sr| sr.msg)
                        && let [.., last] = &mut self.data.wand_many.messages[..]
                    {
                        last.response = Some(smsg);
                    }

                    Ok(true)
                }
                Err(mpsc::TryRecvError::Empty) => Ok(false),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.wand_many_rx = None;
                    Err(rverr!("wand-many channel disconnected"))
                }
            }
        } else {
            Ok(false)
        }
    }
    pub fn cancel_wandmany(&mut self) {
        self.wand_many_rx = None;
        tracing::info!("Wand-many cancelled. Ignoring any output from wand-many server.");
    }
    pub fn is_loading_wandmany_params(&self) -> bool {
        self.wand_many_params_rx.is_some()
    }
    /// Requests the parameters from the wand-many server in a background thread. They are
    /// applied by [`Self::check_wand_many_params`]. With `merge`, they are merged into the
    /// current parameters, otherwise they replace them.
    pub fn request_wand_many_params(&mut self, merge: bool) {
        if self.is_loading_wandmany_params() {
            tracing::warn!("cannot request wand parameters, already loading");
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.wand_many_params_rx = Some((rx, merge));
        let url = self.cfg.prj.wand_many.url.clone();
        let headers = self.cfg.usr.wand_many_headers.clone();
        let headers_cmd =
            Some(self.cfg.prj.wand_many.headers_cmd.clone()).filter(|cmd| !cmd.trim().is_empty());
        let install_uv = self.cfg.prj.wand_many.install_uv;
        let prj_path = self.cfg.current_prj_path().to_path_buf();
        let timeout = self.cfg.prj.wand_many.timeout_s;
        thread::spawn(move || {
            tracing::info!("requesting parameters from wand...");
            let params = headers_cmd
                .map(|cmd| run_cmd(&cmd, &[], &prj_path, install_uv, None, NO_ENV, None))
                .transpose()
                .and_then(|cmd_headers| {
                    request_parameters(&url, headers.as_deref(), cmd_headers.as_deref(), timeout)
                });
            trace_ok_err(tx.send(params));
        });
    }
    /// Returns true if parameters have been received and applied.
    pub fn check_wand_many_params(&mut self) -> RvResult<bool> {
        if let Some((rx, merge)) = &self.wand_many_params_rx {
            let merge = *merge;
            match rx.try_recv() {
                Ok(params) => {
                    self.wand_many_params_rx = None;
                    let params = params?;
                    tracing::info!("received parameters from wand, merge: {merge}");
                    let current = mem::take(&mut self.data.wand_many.param_map);
                    self.data.wand_many.param_map =
                        if merge { current.merge(params) } else { params };
                    Ok(true)
                }
                Err(mpsc::TryRecvError::Empty) => Ok(false),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.wand_many_params_rx = None;
                    Err(rverr!("channel of wand-many parameters disconnected"))
                }
            }
        } else {
            Ok(false)
        }
    }

    pub fn export_logs(&self, dst: &Path) -> RvResult<()> {
        let homefolder = self.cfg.home_folder();
        let log_folder = get_log_folder(Path::new(homefolder));
        tracing::info!("exporting logs from {log_folder:?} to {dst:?}");
        tracing::info!("RV Image version {}", version_label());
        let elf = log_folder.clone();
        let dst = dst.to_path_buf();
        thread::spawn(move || {
            // zip log folder
            let mut zip = zip::ZipWriter::new(fs::File::create(&dst).unwrap());

            let walkdir = WalkDir::new(elf);
            let iter_log = walkdir.into_iter();
            for entry in iter_log {
                if let Some(entry) = trace_ok_err(entry) {
                    let path = entry.path();
                    if path.is_file() {
                        let file_name = osstr_to_str(path.file_name());
                        trace_ok_err(file_name).and_then(|file_name| {
                            trace_ok_err(zip.start_file::<&str, ExtendedFileOptions>(
                                file_name,
                                zip::write::FileOptions::default(),
                            ));
                            trace_ok_err(fs::read(path))
                                .and_then(|buf| trace_ok_err(zip.write_all(&buf)))
                        });
                    }
                }
            }
        });
        Ok(())
    }

    pub fn open_relative_folder(&mut self, new_folder: String) -> RvResult<()> {
        tracing::info!("new opened folder {new_folder}");
        self.thumbnail_cache.clear();
        self.make_reader(self.cfg.clone())?;
        let current_prj_path = self
            .cfg
            .prj
            .connection
            .prj_path(self.cfg.current_prj_path());
        self.data.opened_folder = Some(PathPair::from_relative_path(new_folder, current_prj_path));
        Ok(())
    }

    pub fn load_opened_folder_content(&mut self, sort_params: SortParams) -> RvResult<()> {
        if let (Some(opened_folder), Some(reader)) = (&self.data.opened_folder, &self.reader) {
            let prj_folder = self.cfg.current_prj_path();
            let selector = reader.open_folder(opened_folder.path_absolute(), prj_folder)?;
            self.paths_navigator = PathsNavigator::new(Some(selector), sort_params)?;
        }
        Ok(())
    }

    pub fn check_if_connected(&mut self, sort_params: SortParams) -> RvResult<bool> {
        if let Some(job_id) = self.last_open_folder_job_id {
            let tp_res = self.tp.result(job_id);
            if let Some(res) = tp_res {
                self.last_open_folder_job_id = None;
                res.and_then(|reader| {
                    self.reader = Some(reader);
                    self.load_opened_folder_content(sort_params)?;
                    Ok(true)
                })
            } else {
                Ok(false)
            }
        } else {
            Ok(true)
        }
    }

    pub fn opened_folder_label(&self) -> Option<&str> {
        self.paths_navigator
            .paths_selector()
            .as_ref()
            .map(|ps| ps.folder_label())
    }

    pub fn file_label(&self, idx: usize) -> &str {
        match self
            .paths_navigator
            .paths_selector()
            .and_then(|ps| ps.filtered_idx_file_label_pairs(idx))
        {
            Some(ffl) => ffl.filename.as_str(),
            None => "",
        }
    }

    pub fn cfg_of_opened_folder(&self) -> Option<&Cfg> {
        self.reader().map(|r| r.cfg())
    }

    fn opened_folder(&self) -> Option<&PathPair> {
        self.data.opened_folder.as_ref()
    }

    pub fn connection_data(&self) -> RvResult<ConnectionData> {
        let cfg = self
            .cfg_of_opened_folder()
            .ok_or_else(|| RvError::new("save failed, open folder first"));
        Ok(match self.cfg.prj.connection {
            Connection::Ssh => {
                let ssh_cfg = cfg.map(|cfg| cfg.ssh_cfg())?;
                ConnectionData::Ssh(ssh_cfg)
            }
            Connection::Local => ConnectionData::None,
            Connection::PyHttp => {
                let pyhttp_cfg = cfg
                    .map(|cfg| cfg.prj.py_http_reader_cfg.clone())?
                    .ok_or_else(|| RvError::new("cannot open pyhttp without pyhttp cfg"))?;
                ConnectionData::PyHttp(pyhttp_cfg)
            }
            #[cfg(feature = "azure_blob")]
            Connection::AzureBlob => {
                let azure_blob_cfg = cfg
                    .map(|cfg| cfg.azure_blob_cfg())?
                    .ok_or_else(|| RvError::new("cannot open azure blob without cfg"))?;
                ConnectionData::AzureBlobCfg(azure_blob_cfg)
            }
        })
    }

    pub fn meta_data(
        &self,
        file_selected_idx: Option<usize>,
        is_loading_screen_active: Option<bool>,
    ) -> MetaData {
        let file_path =
            file_selected_idx.and_then(|fsidx| self.paths_navigator.file_path(fsidx).cloned());
        let open_folder = self.opened_folder().cloned();
        let connection_data = if self.reader.is_some() {
            ConnectionData::Ssh(self.cfg.ssh_cfg())
        } else {
            ConnectionData::None
        };
        let export_folder = self
            .cfg_of_opened_folder()
            .map(|cfg| cfg.home_folder().to_string());
        let is_file_list_empty = Some(file_path.is_none());
        let prj_path = self.cfg.current_prj_path();
        MetaData::new(
            file_path,
            file_selected_idx,
            connection_data,
            Some(self.cfg.ssh_cfg()),
            open_folder,
            export_folder,
            MetaDataFlags {
                is_loading_screen_active,
                is_file_list_empty,
            },
            Some(prj_path.to_path_buf()),
        )
    }

    pub fn redo(&mut self, history: &mut History) -> Option<(World, Option<usize>)> {
        self.flags.undo_redo_load = true;
        detail::idx_change_check(
            self.file_selected_idx,
            history.next_world(&self.data.opened_folder),
        )
    }
    pub fn undo(&mut self, history: &mut History) -> Option<(World, Option<usize>)> {
        self.flags.undo_redo_load = true;
        detail::idx_change_check(
            self.file_selected_idx,
            history.prev_world(&self.data.opened_folder),
        )
    }

    fn get_path(&self, idx: usize) -> Option<String> {
        trace_ok_err(
            self.paths_navigator
                .file_path(idx)
                .map(|p| p.path_absolute().to_string())
                .ok_or_else(|| rverr!("index does not have path")),
        )
    }

    fn get_image_meta(&self, world: &World, idx: usize) -> Option<ImageMeta> {
        let file_label = self.paths_navigator.paths_selector().and_then(|ps| {
            ps.filtered_idx_file_label_pairs(idx)
                .map(|ffl| &ffl.filename)
        });

        file_label.map(|file_label| {
            let attrmap = world
                .data
                .tools_data_map
                .get(ATTRIBUTES_NAME)
                .and_then(|d| trace_ok_err(d.specifics.attributes()))
                .and_then(|d| d.get_annos(file_label));
            ImageMeta {
                file_label: file_label.to_string(),
                attrs: attrmap.cloned(),
            }
        })
    }

    fn load_thumbnails(&mut self, world: &World, start: usize, end: usize) -> Vec<ImageMetaPair> {
        (start..end)
            .flat_map(|idx| {
                let path = self.get_path(idx);
                let meta_data = self.get_image_meta(world, idx);

                if let (Some(p), Some(meta)) = (path.as_deref(), meta_data) {
                    let im = if let Some(im) = self.thumbnail_cache.get(p) {
                        Some(im.clone())
                    } else {
                        let in_cache_im = self.read_cached_image(idx).map(|im| {
                            im.and_then(|im| {
                                let im_thumb = im.im.resize(200, 100, FilterType::Lanczos3);
                                let im_rotated_thumb =
                                    trace_ok_err(rotate90(world, im_thumb.clone(), p));
                                im_rotated_thumb.inspect(|im| {
                                    self.thumbnail_cache.insert(p.to_string(), im.clone());
                                })
                            })
                        });
                        trace_ok_err(in_cache_im.map(|im| {
                            im.unwrap_or(DynamicImage::ImageRgb8(ImageBuffer::new(10, 10)))
                        }))
                    };
                    im.map(|im| ImageMetaPair { im, meta })
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
    }

    pub fn load_new_image_if_triggered(
        &mut self,
        world: &World,
        history: &mut History,
    ) -> RvResult<Option<(World, Option<usize>)>> {
        measure_time!("load image if new", {
            let menu_file_selected = measure_time!("before if", {
                self.paths_navigator.file_label_selected_idx()
            });
            let world_idx_pair = if self.file_selected_idx != menu_file_selected
                || self.flags.is_loading_screen_active
            {
                // load new image
                if let Some(selected) = &menu_file_selected {
                    let abs_file_path = menu_file_selected.and_then(|fs| {
                        Some(
                            self.paths_navigator
                                .file_path(fs)?
                                .path_absolute()
                                .replace('\\', "/"),
                        )
                    });
                    let im_read = self.read_image(*selected)?;
                    let meta = self.get_image_meta(world, *selected);
                    tracing::debug!("meta {}", meta.is_some());
                    tracing::debug!("im_read {}", im_read.is_some());
                    tracing::debug!("abs_file_path {}", abs_file_path.is_some());
                    let new_world_idx_pair = match (abs_file_path, im_read, meta) {
                        (Some(fp), Some(ri), Some(meta)) => {
                            tracing::info!("loading {} from {}", ri.info, fp);
                            let im = ri.im;
                            let im = ImageMetaPair { im, meta };
                            self.file_selected_idx = menu_file_selected;
                            self.file_info_selected = Some(ri.info);
                            let mut new_world = world.clone();
                            if !self.cfg.usr.hide_thumbs {
                                let prev_start = if *selected > self.cfg.usr.n_prev_thumbs {
                                    selected - self.cfg.usr.n_prev_thumbs
                                } else {
                                    0
                                };
                                let prev_images =
                                    self.load_thumbnails(&new_world, prev_start, *selected);
                                let n = self.paths_navigator.len_filtered().unwrap_or(0);
                                let next_end = if n > *selected + 1 + self.cfg.usr.n_next_thumbs {
                                    selected + 1 + self.cfg.usr.n_prev_thumbs
                                } else {
                                    n
                                };
                                let next_images =
                                    self.load_thumbnails(&new_world, *selected + 1, next_end);
                                let extra_ims = ThumbIms::new(
                                    prev_images,
                                    next_images,
                                    Some(&im),
                                    self.cfg.usr.thumb_w_max,
                                    self.cfg.usr.thumb_h_max,
                                );
                                new_world.set_extra_images(extra_ims);
                            }
                            new_world.set_background_image(im);
                            new_world.reset_updateview();

                            if !self.flags.undo_redo_load {
                                history.push(Record {
                                    world: world.clone(),
                                    actor: LOAD_ACTOR_NAME,
                                    file_label_idx: self.file_selected_idx,
                                    opened_folder: self
                                        .data
                                        .opened_folder
                                        .as_ref()
                                        .map(|of| of.path_absolute().to_string()),
                                });
                            }
                            self.flags.undo_redo_load = false;
                            self.flags.is_loading_screen_active = false;
                            (new_world, self.file_selected_idx)
                        }
                        _ => {
                            thread::sleep(Duration::from_millis(2));

                            tracing::debug!("still loading...");
                            self.file_selected_idx = menu_file_selected;
                            self.flags.is_loading_screen_active = true;
                            let mut new_world = world.clone();

                            detail::draw_loading_dots(
                                new_world.data.im_background_mut(),
                                self.loading_screen_animation_counter,
                            );
                            new_world.reset_updateview();
                            (new_world, self.file_selected_idx)
                        }
                    };
                    Some(new_world_idx_pair)
                } else {
                    None
                }
            } else {
                None
            };
            self.loading_screen_animation_counter += 1;
            if self.loading_screen_animation_counter == u128::MAX {
                self.loading_screen_animation_counter = 0;
            }
            Ok(world_idx_pair)
        })
    }
}

#[cfg(test)]
use {
    crate::{
        file_util::DEFAULT_TMPDIR,
        tools_data::{BboxToolData, ToolsData},
    },
    rvimage_domain::{ShapeI, make_test_bbs},
    std::str::FromStr,
};
#[cfg(test)]
pub fn make_data(image_file: &Path) -> ToolsDataMap {
    use crate::tools_data::VisibleInactiveToolsState;

    let test_export_folder = DEFAULT_TMPDIR.clone();

    match fs::create_dir(&test_export_folder) {
        Ok(_) => (),
        Err(e) => {
            println!("{e:?}");
        }
    }

    let mut bbox_data = BboxToolData::new();
    bbox_data
        .label_info
        .push("x".to_string(), None, None)
        .unwrap();
    bbox_data
        .label_info
        .remove_catidx(0, &mut bbox_data.annotations_map);
    let mut bbs = make_test_bbs();
    bbs.extend(bbs.clone());
    bbs.extend(bbs.clone());
    bbs.extend(bbs.clone());
    bbs.extend(bbs.clone());
    bbs.extend(bbs.clone());
    bbs.extend(bbs.clone());
    bbs.extend(bbs.clone());

    let annos = bbox_data.get_annos_mut(
        image_file.as_os_str().to_str().unwrap(),
        ShapeI::new(10, 10),
    );
    if let Some(a) = annos {
        for bb in bbs {
            a.add_bb(bb, 0, crate::InstanceLabelDisplay::IndexLr);
        }
    }

    let data = HashMap::from([(
        BBOX_NAME.to_string(),
        ToolsData::new(
            ToolSpecifics::Bbox(bbox_data),
            VisibleInactiveToolsState::default(),
        ),
    )]);
    ToolsDataMap::from(data)
}

impl Drop for Control {
    fn drop(&mut self) {
        trace_ok_warn(detail::remove_lock_file(self.cfg.current_prj_path()));
    }
}

#[test]
fn test_save_load() {
    let tdm = make_data(&PathBuf::from_str("dummyfile").unwrap());
    let cfg = {
        let mut tmp = Cfg::default();
        tmp.usr.n_autosaves = Some(59);
        tmp
    };
    let opened_folder_name = "dummy_opened_folder";
    let export_folder = cfg.tmpdir();
    let export_file = PathBuf::new().join(export_folder).join("export.json");
    let opened_folder = Some(opened_folder_name.to_string());
    detail::save(
        opened_folder.as_deref(),
        &tdm,
        &export_file,
        &cfg,
        &WandManyData::default(),
        &AugmentationData::default(),
        "",
    )
    .unwrap();

    defer_file_removal!(&export_file);

    let loaded = detail::load(&export_file).unwrap();
    assert_eq!(tdm, loaded.tdm);
    assert_eq!(cfg.prj, loaded.cfg_prj);
}

#[test]
fn test_load_resets_data_missing_in_older_projects() {
    use crate::test_helpers::{get_ctrl, get_test_folder, tmp_copy};

    let mut ctrl = get_ctrl();
    // data of the previously opened project
    ctrl.data.augmentation.fix_seed = true;
    ctrl.data.augmentation.seed = 42;
    ctrl.data.wand_many.subfolders_to_exclude = vec!["previous".into()];

    let older_prj = tmp_copy(&get_test_folder().join("rvprj_v4-0.json"));
    defer_file_removal!(&older_prj);
    ctrl.load(older_prj.clone()).unwrap();

    assert_eq!(ctrl.data.augmentation, AugmentationData::default());
    assert!(ctrl.data.wand_many.subfolders_to_exclude.is_empty());
}
