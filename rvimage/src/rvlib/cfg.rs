use crate::{
    cache::FileCacheCfgArgs,
    file_util::{
        self, DEFAULT_PRJ_PATH, DEFAULT_TMPDIR, copy_and_unzip, dl_and_unzip, path_to_str,
    },
    result::trace_ok_err,
    sort_params::SortParams,
    ssh,
};
use rvimage_domain::{RvResult, rverr, to_rv};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fmt::Debug,
    fs,
    path::{Path, PathBuf},
};
use tracing::{info, warn};

#[cfg(feature = "azure_blob")]
#[derive(Deserialize, Serialize, Debug, Default, Clone, PartialEq, Eq)]
pub struct AzureBlobCfgLegacy {
    pub connection_string_path: String,
    pub container_name: String,
    pub prefix: String,
}
#[derive(Deserialize, Serialize, Debug, Default, Clone, PartialEq, Eq)]
pub struct SshCfgLegacy {
    pub user: String,
    pub ssh_identity_file_path: String,
    n_reconnection_attempts: Option<usize>,
    pub remote_folder_paths: Vec<String>,
    pub address: String,
}
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct CfgLegacy {
    pub connection: Connection,
    pub cache: Cache,
    http_address: Option<String>,
    tmpdir: Option<String>,
    current_prj_path: Option<PathBuf>,
    pub file_cache_args: Option<FileCacheCfgArgs>,
    pub ssh_cfg: SshCfgLegacy,
    pub home_folder: Option<String>,
    pub py_http_reader_cfg: Option<PyHttpReaderCfg>,
    pub darkmode: Option<bool>,
    pub n_autosaves: Option<u8>,
    pub import_old_path: Option<String>,
    pub import_new_path: Option<String>,
    #[cfg(feature = "azure_blob")]
    pub azure_blob_cfg: Option<AzureBlobCfgLegacy>,
}
impl CfgLegacy {
    pub fn to_cfg(self) -> Cfg {
        let usr = CfgUsr {
            darkmode: self.darkmode,
            n_autosaves: self.n_autosaves,
            home_folder: self.home_folder,
            cache: self.cache,
            tmpdir: self.tmpdir,
            current_prj_path: self.current_prj_path,
            file_cache_args: self.file_cache_args.unwrap_or_default(),
            image_change_delay_on_held_key_ms: get_image_change_delay_on_held_key_ms(),

            ssh: SshCfgUsr {
                user: self.ssh_cfg.user,
                ssh_identity_file_path: self.ssh_cfg.ssh_identity_file_path,
                n_reconnection_attempts: self.ssh_cfg.n_reconnection_attempts,
            },
            n_prev_thumbs: get_default_n_thumbs(),
            n_next_thumbs: get_default_n_thumbs(),
            thumb_w_max: get_default_thumb_w_max(),
            thumb_h_max: get_default_thumb_h_max(),
            hide_thumbs: true,
            hide_logs: false,
            thumb_attrs_view: false,
            azure_blob: None,
            wand_many_headers: None,
        };
        let prj = CfgPrj {
            connection: self.connection,
            http_address: self.http_address,
            py_http_reader_cfg: self.py_http_reader_cfg,
            ssh: SshCfgPrj {
                remote_folder_paths: self.ssh_cfg.remote_folder_paths,
                address: self.ssh_cfg.address,
            },
            azure_blob: self.azure_blob_cfg.map(|ab| AzureBlobCfgPrj {
                connection_string_path: ab.connection_string_path,
                container_name: ab.container_name,
                prefix: ab.prefix,
                blob_list_timeout_s: get_blob_list_timeout_s(),
                connection_string_cmd: String::new(),
                install_uv: false,
            }),
            sort_params: SortParams::default(),
            wand_server: WandServerCfg::default(),
            wand_many: WandManyCfg::default(),
            augmentation: AugmentationCfg::default(),
            anno_stats_cmd: AnnoStatsCmdCfg::default(),
        };
        Cfg { usr, prj }
    }
}

pub fn get_cfg_path_legacy(homefolder: &Path) -> PathBuf {
    homefolder.join("rv_cfg.toml")
}

pub fn get_cfg_path_usr(homefolder: &Path) -> PathBuf {
    homefolder.join("rv_cfg_usr.toml")
}

pub fn get_cfg_path_prj(homefolder: &Path) -> PathBuf {
    homefolder.join("rv_cfg_prjtmp.toml")
}

pub fn get_cfg_tmppath(cfg: &Cfg) -> PathBuf {
    Path::new(cfg.tmpdir())
        .join(".rvimage")
        .join("rv_cfg_tmp.toml")
}

pub fn get_log_folder(homefolder: &Path) -> PathBuf {
    homefolder.join("logs")
}

fn parse_toml_str<CFG: Debug + DeserializeOwned + Default>(toml_str: &str) -> RvResult<CFG> {
    match toml::from_str(toml_str) {
        Ok(cfg) => Ok(cfg),
        Err(_) => {
            // lets try replacing \ by / and see if we can parse it
            let toml_str = toml_str.replace('\\', "/");
            match toml::from_str(&toml_str) {
                Ok(cfg) => Ok(cfg),
                Err(_) => {
                    // lets try replacing " by ' and see if we can parse it
                    let toml_str = toml_str.replace('"', "'");
                    toml::from_str(&toml_str)
                        .map_err(|e| rverr!("failed to parse cfg due to {e:?}"))
                }
            }
        }
    }
}

pub fn read_cfg_gen<CFG: Debug + DeserializeOwned + Default>(
    cfg_toml_path: &Path,
) -> RvResult<CFG> {
    if cfg_toml_path.exists() {
        let toml_str = file_util::read_to_string(cfg_toml_path)?;
        parse_toml_str(&toml_str)
    } else {
        warn!("cfg {cfg_toml_path:?} file does not exist. using default cfg");
        Ok(CFG::default())
    }
}

fn read_cfg_from_paths(
    cfg_toml_path_usr: &Path,
    cfg_toml_path_prj: &Path,
    cfg_toml_path_legacy: &Path,
) -> RvResult<Cfg> {
    if cfg_toml_path_usr.exists() || cfg_toml_path_prj.exists() {
        let usr = read_cfg_gen::<CfgUsr>(cfg_toml_path_usr)?;
        let prj = read_cfg_gen::<CfgPrj>(cfg_toml_path_prj)?;
        Ok(Cfg { usr, prj })
    } else if cfg_toml_path_legacy.exists() {
        tracing::warn!("using legacy cfg file {cfg_toml_path_legacy:?}");
        let legacy = read_cfg_gen::<CfgLegacy>(cfg_toml_path_legacy)?;
        Ok(legacy.to_cfg())
    } else {
        tracing::info!("no cfg file found. using default cfg");
        Ok(Cfg::default())
    }
}

pub fn write_cfg_str(cfg_str: &str, p: &Path, log: bool) -> RvResult<()> {
    file_util::write(p, cfg_str)?;
    if log {
        info!("wrote cfg to {p:?}");
    }
    Ok(())
}

#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone, Copy, Default)]
pub enum Connection {
    Ssh,
    PyHttp,
    #[cfg(feature = "azure_blob")]
    AzureBlob,
    #[default]
    Local,
}
impl Connection {
    /// Returns `prj_path` if file paths of this connection are stored relative to the project folder.
    pub fn prj_path<'a>(&self, prj_path: &'a Path) -> Option<&'a Path> {
        match self {
            Connection::Local => Some(prj_path),
            Connection::Ssh | Connection::PyHttp => None,
            #[cfg(feature = "azure_blob")]
            Connection::AzureBlob => None,
        }
    }
    /// Folder that file paths relative to the project need to be joined with, if this connection has such paths.
    pub fn base_folder(&self, prj_path: &Path) -> Option<String> {
        self.prj_path(prj_path)
            .and_then(|p| p.parent())
            .and_then(|p| p.to_str())
            .map(|p| p.replace('\\', "/"))
    }
}
#[derive(Deserialize, Serialize, Debug, Eq, PartialEq, Clone, Default)]
pub enum Cache {
    #[default]
    FileCache,
    NoCache,
}
#[derive(Deserialize, Serialize, Debug, Default, Clone, PartialEq, Eq)]
pub struct SshCfgUsr {
    pub user: String,
    pub ssh_identity_file_path: String,
    n_reconnection_attempts: Option<usize>,
}
#[derive(Deserialize, Serialize, Debug, Default, Clone, PartialEq, Eq)]
pub struct SshCfgPrj {
    pub remote_folder_paths: Vec<String>,
    pub address: String,
}
#[derive(Deserialize, Serialize, Debug, Default, Clone, PartialEq, Eq)]
pub struct SshCfg {
    pub usr: SshCfgUsr,
    pub prj: SshCfgPrj,
}
impl SshCfg {
    pub fn n_reconnection_attempts(&self) -> usize {
        let default = 5;
        self.usr.n_reconnection_attempts.unwrap_or(default)
    }
}

fn get_blob_list_timeout_s() -> u64 {
    10
}

#[cfg(feature = "azure_blob")]
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq)]
pub struct AzureBlobCfgPrj {
    #[serde(default)]
    pub connection_string_path: String,
    pub container_name: String,
    pub prefix: String,
    #[serde(default = "get_blob_list_timeout_s")]
    pub blob_list_timeout_s: u64,
    /// Run when connecting; stdout is parsed like the content of the file at
    /// `connection_string_path`. Used if the user's `connection_string` is empty.
    #[serde(default)]
    pub connection_string_cmd: String,
    /// Install uv if the connection string command starts with `uv` and uv is missing.
    #[serde(default)]
    pub install_uv: bool,
}

#[cfg(feature = "azure_blob")]
impl Default for AzureBlobCfgPrj {
    fn default() -> Self {
        Self {
            connection_string_path: "".to_string(),
            container_name: "".to_string(),
            prefix: "".to_string(),
            blob_list_timeout_s: get_blob_list_timeout_s(),
            connection_string_cmd: "".to_string(),
            install_uv: false,
        }
    }
}

#[cfg(feature = "azure_blob")]
#[derive(Deserialize, Serialize, Debug, Default, Clone, PartialEq, Eq)]
pub struct AzureBlobCfgUsr {
    #[serde(default)]
    pub connection_string: String,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, Debug, Clone)]
pub enum CmdServerSrc {
    LocalZip(String),
    LocalFolder(String),
    UrlZip(String),
    Gitrepo(String),
}
impl Default for CmdServerSrc {
    fn default() -> Self {
        CmdServerSrc::Gitrepo("".into())
    }
}

impl CmdServerSrc {
    pub fn put_to_dst(&self, prj_path: &Path, dst_folder: &Path) -> RvResult<()> {
        match self {
            CmdServerSrc::LocalZip(zip_path) => {
                let zip_path = file_util::relative_to_prj_path(prj_path, zip_path)?;
                copy_and_unzip(zip_path.as_path(), dst_folder)
            }
            CmdServerSrc::UrlZip(url) => dl_and_unzip(url, dst_folder),
            CmdServerSrc::LocalFolder(folder_path) => {
                let folder_path = file_util::relative_to_prj_path(prj_path, folder_path)?;
                std::fs::create_dir_all(dst_folder).map_err(to_rv)?;
                file_util::copy_folder_recursively(folder_path.as_path(), dst_folder)
                    .map_err(to_rv)?;
                Ok(())
            }
            CmdServerSrc::Gitrepo(repo) => {
                let repo = if file_util::is_url(repo) {
                    repo.to_string()
                } else {
                    let repo_path = file_util::relative_to_prj_path(prj_path, repo)?;
                    path_to_str(&repo_path)?.to_string()
                };
                let repo = repo.replace('\\', "/");
                let repo_name = repo
                    .rsplit('/')
                    .next()
                    .unwrap_or(&repo)
                    .trim_end_matches(".git");
                let dst_folder = dst_folder.join(repo_name);

                // Ensure parent directory exists, but not the clone destination
                if let Some(parent) = dst_folder.parent() {
                    fs::create_dir_all(parent).map_err(to_rv)?;
                }

                // gix::prepare_clone expects the destination to not exist
                if dst_folder.exists() {
                    fs::remove_dir_all(&dst_folder).map_err(to_rv)?;
                }

                tracing::info!("cloning git repo {repo} to {dst_folder:?}...");
                let mut prepare = gix::prepare_clone(repo, &dst_folder).map_err(to_rv)?;
                let (mut checkout, _) = prepare
                    .fetch_then_checkout(
                        gix::progress::Discard,
                        &std::sync::atomic::AtomicBool::new(false),
                    )
                    .map_err(to_rv)?;
                checkout
                    .main_worktree(
                        gix::progress::Discard,
                        &std::sync::atomic::AtomicBool::new(false),
                    )
                    .map_err(to_rv)?;
                Ok(())
            }
        }
    }
    pub fn relative_working_dir(&self) -> &str {
        match self {
            CmdServerSrc::LocalZip(zip_path) => zip_path
                .trim_end_matches(".zip")
                .rsplit('/')
                .next()
                .unwrap_or(""),
            CmdServerSrc::UrlZip(url) => url
                .trim_end_matches(".zip")
                .rsplit('/')
                .next()
                .unwrap_or(""),
            CmdServerSrc::Gitrepo(rep) => rep
                .rsplit('/')
                .next()
                .unwrap_or("")
                .trim_end_matches(".git"),
            CmdServerSrc::LocalFolder(folder_path) => folder_path.rsplit('/').next().unwrap_or(""),
        }
    }
}

fn get_default_on_install_uv() -> bool {
    true
}

#[derive(Deserialize, Serialize, Debug, Default, Clone, PartialEq, Eq)]
pub struct WandServerCfg {
    pub src: CmdServerSrc,
    pub additional_files: Vec<String>,
    pub setup_cmd: String,
    pub setup_args: Vec<String>,
    pub local_folder: Option<String>,
    #[serde(default = "get_default_on_install_uv")]
    pub install_uv: bool,
}

fn get_wandmany_default_timeout() -> usize {
    600
}

/// In contrast to annotations of the currently opened image in the tool's predictive labelling setting,
/// this wand-cfg is about annotating the whole project.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq)]
pub struct WandManyCfg {
    pub url: String,
    #[serde(default = "get_wandmany_default_timeout")]
    pub timeout_s: usize,
    pub prj_name: String,
    /// Run on each request; stdout is parsed like the user's `wand_many_headers`.
    #[serde(default)]
    pub headers_cmd: String,
    /// Install uv if the headers command starts with `uv` and uv is missing.
    #[serde(default)]
    pub install_uv: bool,
}

impl Default for WandManyCfg {
    fn default() -> Self {
        Self {
            url: "".into(),
            timeout_s: get_wandmany_default_timeout(),
            prj_name: "".to_string(),
            headers_cmd: "".to_string(),
            install_uv: false,
        }
    }
}

fn get_augmentation_default_timeout() -> usize {
    60
}

/// Server that augments the current image and its annotations.
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq)]
pub struct AugmentationCfg {
    pub url: String,
    #[serde(default = "get_augmentation_default_timeout")]
    pub timeout_s: usize,
}

impl Default for AugmentationCfg {
    fn default() -> Self {
        Self {
            url: "http://localhost:8000".into(),
            timeout_s: get_augmentation_default_timeout(),
        }
    }
}

/// Command that receives annotations via stdin and prints annotation statistics records as json to stdout.
#[derive(Deserialize, Serialize, Debug, Default, Clone, PartialEq, Eq)]
pub struct AnnoStatsCmdCfg {
    #[serde(default)]
    pub cmd: String,
    /// Provide the paths of the annotated images' copies in the file cache, original paths without cache.
    #[serde(default)]
    pub include_images: bool,
}

#[cfg(feature = "azure_blob")]
#[derive(Deserialize, Serialize, Debug, Default, Clone, PartialEq, Eq)]
pub struct AzureBlobCfg {
    pub prj: AzureBlobCfgPrj,
    pub usr: AzureBlobCfgUsr,
}

#[derive(Deserialize, Serialize, Debug, Default, Clone, PartialEq, Eq)]
pub struct PyHttpReaderCfg {
    pub server_addresses: Vec<String>,
}

#[derive(Deserialize, Serialize, Default, Clone, Debug, PartialEq, Eq)]
pub enum ExportPathConnection {
    Ssh,
    #[default]
    Local,
}
impl ExportPathConnection {
    pub fn write_bytes(
        &self,
        data: &[u8],
        dst_path: &Path,
        ssh_cfg: Option<&SshCfg>,
    ) -> RvResult<()> {
        match (self, ssh_cfg) {
            (ExportPathConnection::Ssh, Some(ssh_cfg)) => {
                let sess = ssh::auth(ssh_cfg)?;
                ssh::write_bytes(data, dst_path, &sess).map_err(to_rv)?;
                Ok(())
            }
            (ExportPathConnection::Local, _) => {
                file_util::write(dst_path, data)?;
                Ok(())
            }
            (ExportPathConnection::Ssh, None) => Err(rverr!("cannot save to ssh. config missing")),
        }
    }
    pub fn write(&self, data_str: &str, dst_path: &Path, ssh_cfg: Option<&SshCfg>) -> RvResult<()> {
        self.write_bytes(data_str.as_bytes(), dst_path, ssh_cfg)
    }
    pub fn read(&self, src_path: &Path, ssh_cfg: Option<&SshCfg>) -> RvResult<String> {
        match (self, ssh_cfg) {
            (ExportPathConnection::Ssh, Some(ssh_cfg)) => {
                let sess = ssh::auth(ssh_cfg)?;
                let read_bytes = ssh::download(path_to_str(src_path)?, &sess)?;
                String::from_utf8(read_bytes).map_err(to_rv)
            }
            (ExportPathConnection::Local, _) => file_util::read_to_string(src_path),
            (ExportPathConnection::Ssh, None) => {
                Err(rverr!("cannot read from ssh. config missing"))
            }
        }
    }
}
#[derive(Deserialize, Serialize, Default, Clone, Debug, PartialEq, Eq)]
pub struct ExportPath {
    pub path: PathBuf,
    pub conn: ExportPathConnection,
}

pub enum Style {
    Dark,
    Light,
}

fn get_default_n_thumbs() -> usize {
    4
}
fn get_default_thumb_w_max() -> u32 {
    200
}
fn get_default_thumb_h_max() -> u32 {
    100
}

fn get_default_n_autosaves() -> Option<u8> {
    Some(2)
}

fn get_image_change_delay_on_held_key_ms() -> u64 {
    300
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct CfgUsr {
    pub darkmode: Option<bool>,
    #[serde(default = "get_default_n_autosaves")]
    pub n_autosaves: Option<u8>,

    #[serde(default = "get_image_change_delay_on_held_key_ms")]
    pub image_change_delay_on_held_key_ms: u64,

    // This is only variable to make the CLI and tests not override your config.
    // You shall not change this when actually running RV Image.
    pub home_folder: Option<String>,

    pub cache: Cache,
    tmpdir: Option<String>,
    current_prj_path: Option<PathBuf>,
    #[serde(default)]
    pub file_cache_args: FileCacheCfgArgs,
    pub ssh: SshCfgUsr,
    #[serde(default = "get_default_n_thumbs")]
    pub n_prev_thumbs: usize,
    #[serde(default = "get_default_n_thumbs")]
    pub n_next_thumbs: usize,
    #[serde(default = "get_default_thumb_w_max")]
    pub thumb_w_max: u32,
    #[serde(default = "get_default_thumb_h_max")]
    pub thumb_h_max: u32,
    #[serde(default)]
    pub hide_thumbs: bool,
    #[serde(default)]
    pub hide_logs: bool,
    #[serde(default)]
    pub thumb_attrs_view: bool,
    #[serde(default)]
    pub azure_blob: Option<AzureBlobCfgUsr>,
    #[serde(default)]
    pub wand_many_headers: Option<String>,
}

impl CfgUsr {
    pub fn get_n_autosaves(&self) -> u8 {
        self.n_autosaves
            .unwrap_or(get_default_n_autosaves().unwrap())
    }
    pub fn show_thumbs(&self) -> bool {
        !self.hide_thumbs || self.thumb_attrs_view
    }
    pub fn show_main_image(&self) -> bool {
        !self.thumb_attrs_view
    }
    pub fn show_logs(&self) -> bool {
        !self.hide_logs
    }
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct CfgPrj {
    pub py_http_reader_cfg: Option<PyHttpReaderCfg>,
    pub connection: Connection,
    http_address: Option<String>,
    pub ssh: SshCfgPrj,
    #[cfg(feature = "azure_blob")]
    pub azure_blob: Option<AzureBlobCfgPrj>,
    #[serde(default)]
    pub sort_params: SortParams,
    #[serde(default)]
    pub wand_server: WandServerCfg,
    #[serde(default)]
    pub wand_many: WandManyCfg,
    #[serde(default)]
    pub augmentation: AugmentationCfg,
    #[serde(default)]
    pub anno_stats_cmd: AnnoStatsCmdCfg,
}
#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Cfg {
    pub usr: CfgUsr,
    pub prj: CfgPrj,
}

impl Cfg {
    /// for multiple cli instances to run in parallel
    pub fn with_unique_folders() -> Self {
        let mut cfg = Self::default();
        let uuid_str = format!("{}", uuid::Uuid::new_v4());
        let tmpdir_str = DEFAULT_TMPDIR
            .to_str()
            .expect("default tmpdir does not exist. cannot work without")
            .to_string();
        cfg.usr.tmpdir = Some(format!("{tmpdir_str}/rvimage_tmp_{uuid_str}"));
        let tmp_homedir = format!("{tmpdir_str}/rvimage_home_{uuid_str}");

        // copy user cfg to tmp homedir
        trace_ok_err(fs::create_dir_all(&tmp_homedir));
        if let Some(home_folder) = &cfg.usr.home_folder {
            let usrcfg_path = get_cfg_path_usr(Path::new(home_folder));
            if usrcfg_path.exists()
                && let Some(filename) = usrcfg_path.file_name()
            {
                trace_ok_err(fs::copy(
                    &usrcfg_path,
                    Path::new(&tmp_homedir).join(filename),
                ));
            }
        }
        cfg.usr.home_folder = Some(tmp_homedir);
        cfg
    }
    pub fn ssh_cfg(&self) -> SshCfg {
        SshCfg {
            usr: self.usr.ssh.clone(),
            prj: self.prj.ssh.clone(),
        }
    }
    #[cfg(feature = "azure_blob")]
    pub fn azure_blob_cfg(&self) -> Option<AzureBlobCfg> {
        match (self.prj.azure_blob.as_ref(), self.usr.azure_blob.as_ref()) {
            (Some(prj), Some(usr)) => Some(AzureBlobCfg {
                prj: prj.clone(),
                usr: usr.clone(),
            }),
            (Some(prj), None) => Some(AzureBlobCfg {
                prj: prj.clone(),
                usr: AzureBlobCfgUsr::default(),
            }),
            _ => None,
        }
    }
    pub fn home_folder(&self) -> &str {
        let ef = self.usr.home_folder.as_deref();
        match ef {
            None => file_util::get_default_homedir(),
            Some(ef) => ef,
        }
    }

    pub fn tmpdir(&self) -> &str {
        match &self.usr.tmpdir {
            Some(td) => td.as_str(),
            None => DEFAULT_TMPDIR.to_str().unwrap(),
        }
    }

    pub fn http_address(&self) -> &str {
        match &self.prj.http_address {
            Some(http_addr) => http_addr,
            None => "127.0.0.1:5432",
        }
    }

    pub fn current_prj_path(&self) -> &Path {
        if let Some(pp) = &self.usr.current_prj_path {
            pp
        } else {
            &DEFAULT_PRJ_PATH
        }
    }
    pub fn set_current_prj_path(&mut self, pp: PathBuf) {
        self.usr.current_prj_path = Some(pp);
    }
    pub fn unset_current_prj_path(&mut self) {
        self.usr.current_prj_path = None;
    }

    pub fn write(&self) -> RvResult<()> {
        let homefolder = Path::new(self.home_folder());
        let cfg_usr_path = get_cfg_path_usr(homefolder);
        if let Some(cfg_parent) = cfg_usr_path.parent() {
            fs::create_dir_all(cfg_parent).map_err(to_rv)?;
        }
        let cfg_usr_str = toml::to_string_pretty(&self.usr).map_err(to_rv)?;
        let log = true;
        write_cfg_str(&cfg_usr_str, &cfg_usr_path, log).and_then(|_| {
            let cfg_prj_path = get_cfg_path_prj(homefolder);
            let cfg_prj_str = toml::to_string_pretty(&self.prj).map_err(to_rv)?;
            write_cfg_str(&cfg_prj_str, &cfg_prj_path, log)
        })
    }
    pub fn read(homefolder: &Path) -> RvResult<Self> {
        let cfg_toml_path_usr = get_cfg_path_usr(homefolder);
        let cfg_toml_path_prj = get_cfg_path_prj(homefolder);
        let cfg_toml_path_legacy = get_cfg_path_legacy(homefolder);
        read_cfg_from_paths(
            &cfg_toml_path_usr,
            &cfg_toml_path_prj,
            &cfg_toml_path_legacy,
        )
    }
}
impl Default for Cfg {
    fn default() -> Self {
        let usr = CfgUsr::default();
        let prj = CfgPrj::default();

        let mut cfg = Cfg { usr, prj };
        cfg.usr.current_prj_path = Some(DEFAULT_PRJ_PATH.to_path_buf());
        cfg.usr.n_prev_thumbs = get_default_n_thumbs();
        cfg.usr.n_next_thumbs = get_default_n_thumbs();
        cfg.usr.thumb_w_max = get_default_thumb_w_max();
        cfg.usr.thumb_h_max = get_default_thumb_h_max();
        cfg.usr.hide_thumbs = true;
        cfg
    }
}
#[cfg(test)]
use file_util::get_default_homedir;

#[test]
fn test_default_cfg_paths() {
    get_default_homedir();
    DEFAULT_PRJ_PATH.to_str().unwrap();
    DEFAULT_TMPDIR.to_str().unwrap();
}

#[test]
fn test_wand_many_headers_persist() {
    let home_folder =
        std::env::temp_dir().join(format!("rvimage-headers-{}", uuid::Uuid::new_v4()));
    let mut cfg = Cfg::default();
    cfg.usr.home_folder = Some(home_folder.to_str().unwrap().to_string());
    for headers in [
        Some("Bearer test-token".to_string()),
        Some(r#"{"Authorization":"Bearer test-token","X-Api-Key":"test-key"}"#.to_string()),
        None,
    ] {
        cfg.usr.wand_many_headers = headers.clone();
        cfg.write().unwrap();
        let saved = Cfg::read(&home_folder).unwrap();
        assert_eq!(saved.usr.wand_many_headers, headers);
    }
    fs::remove_dir_all(home_folder).unwrap();
}

#[test]
fn test_read_cfg_legacy() {
    let test_folder = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/test_data");
    let cfg_toml_path_usr = test_folder.join("rv_cfg_usr_doesntexist.toml");
    let cfg_toml_path_prj = test_folder.join("rv_cfg_prj_doesntexist.toml");
    let cfg_toml_path_legacy = test_folder.join("rv_cfg_legacy.toml");
    let cfg = read_cfg_from_paths(
        &cfg_toml_path_usr,
        &cfg_toml_path_prj,
        &cfg_toml_path_legacy,
    )
    .unwrap();
    assert_eq!(
        cfg.usr.current_prj_path,
        Some(PathBuf::from("/Users/ultrauser/Desktop/ultra.json"))
    );
    assert_eq!(cfg.usr.darkmode, Some(true));
    assert_eq!(cfg.usr.ssh.user, "someuser");
    assert_eq!(cfg.prj.ssh.address, "73.42.73.42")
}

#[cfg(test)]
fn make_cfg_str(ssh_identity_filepath: &str) -> String {
    let part1 = r#"
[usr]
n_autosaves = 10
image_change_delay_on_held_key_ms = 10
cache = "FileCache"
current_prj_path = "someprjpath.json"

[usr.file_cache_args]
n_prev_images = 4
n_next_images = 8
n_threads = 2
clear_on_close = true
cachedir = "C:/Users/ShafeiB/.rvimage/cache"

[usr.ssh]
user = "auser"
ssh_identity_file_path ="#;

    let part2 = r#"
[prj]
connection = "Local"

[prj.py_http_reader_cfg]
server_addresses = [
    "http://localhost:8000/somewhere",
    "http://localhost:8000/elsewhere",
]

[prj.ssh]
remote_folder_paths = ["/"]
address = "12.11.10.13:22"

[prj.sort_params]
kind = "Natural"
sort_by_filename = false
"#;

    format!("{part1} {ssh_identity_filepath} {part2}")
}

#[test]
fn test_parse_toml() {
    fn test(ssh_path: &str, ssh_path_expected: &str) {
        let toml_str = make_cfg_str(ssh_path);
        let cfg: Cfg = parse_toml_str(&toml_str).unwrap();
        assert_eq!(cfg.usr.ssh.ssh_identity_file_path, ssh_path_expected);
    }
    test("\"c:\\somehome\\.ssh\\id_rsa\"", "c:/somehome/.ssh/id_rsa");
    test(
        "'c:\\some home\\.ssh\\id_rsa'",
        "c:\\some home\\.ssh\\id_rsa",
    );
    test("\"/s omehome\\.ssh\\id_rsa\"", "/s omehome/.ssh/id_rsa");
    test("'/some home/.ssh/id_rsa'", "/some home/.ssh/id_rsa");
}
