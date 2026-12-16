use std::collections::HashSet;
use std::path::{Path, PathBuf};

use egui::{RichText, Ui};
use rvimage_domain::{RvResult, to_rv};
use walkdir::WalkDir;

use crate::image_reader::SUPPORTED_EXTENSIONS;
use crate::menu::ui_util::{confirm_modal, text_edit_singleline_noselect};
use crate::{control::Control, file_util};

pub struct PendingFolderUpload {
    pub src_root: PathBuf,
    pub dst_root: String,
    pub n_folders: usize,
    pub files_and_targets: Vec<(PathBuf, String)>,
}

pub struct UploadCreateState {
    pub target_folder_buffer: String,
    pub folder_selection_options: Vec<String>,
    pub show_new_modal: bool,
    pub include_subfolders: bool,
    pub pending_folder_upload: Option<PendingFolderUpload>,
}

impl Default for UploadCreateState {
    fn default() -> Self {
        Self {
            target_folder_buffer: String::new(),
            folder_selection_options: Vec::new(),
            show_new_modal: false,
            include_subfolders: true,
            pending_folder_upload: None,
        }
    }
}

fn has_supported_image_ext(p: &Path) -> bool {
    match file_util::osstr_to_str(p.extension()) {
        Ok(ext_) => SUPPORTED_EXTENSIONS
            .iter()
            .any(|ext| ext.strip_prefix('.') == Some(ext_)),
        Err(_) => false,
    }
}

fn pair_with_single_target(src_files: &[PathBuf], target_folder: &str) -> Vec<(PathBuf, String)> {
    src_files
        .iter()
        .map(|p| (p.clone(), target_folder.to_string()))
        .collect()
}

fn join_target_folder(base_target: &str, root: &Path, file: &Path) -> RvResult<String> {
    let rel = file.strip_prefix(root).map_err(to_rv)?;
    let rel_parent = match rel.parent() {
        Some(p) => file_util::path_to_str(p)?.replace('\\', "/"),
        None => String::new(),
    };
    let rel_parent = rel_parent.trim_matches('/');
    if rel_parent.is_empty() {
        Ok(base_target.to_string())
    } else if base_target.is_empty() {
        Ok(rel_parent.to_string())
    } else {
        let base = base_target.replace('\\', "/");
        let base = base.trim_end_matches('/');
        Ok(format!("{base}/{rel_parent}"))
    }
}

fn collect_folder_uploads(
    root: &Path,
    base_target: &str,
    include_subfolders: bool,
) -> RvResult<Vec<(PathBuf, String)>> {
    let walker = if include_subfolders {
        WalkDir::new(root)
    } else {
        WalkDir::new(root).max_depth(1)
    };
    let mut out = Vec::new();
    for entry in walker {
        let entry = entry.map_err(to_rv)?;
        let path = entry.path();
        if entry.file_type().is_file() && has_supported_image_ext(path) {
            let target = join_target_folder(base_target, root, path)?;
            out.push((path.to_path_buf(), target));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

pub fn upload(
    ui: &mut Ui,
    upload_create_state: &mut UploadCreateState,
    are_tools_active: &mut bool,
    ctrl: &mut Control,
) -> RvResult<()> {
    let mut result_upload = Ok(());
    egui::modal::Modal::new(egui::Id::unique("upload+create+folder")).show(ui.ctx(), |ui| {
        egui::Resize::default()
            .default_height(150.0)
            .default_width(280.0)
            .show(ui, |ui| {
                ui.heading("Upload");
                let progress = ctrl.upload_progress();
                if let Err(e) = progress {
                    result_upload = Err(e);
                } else if let Ok(Some(upload_progress)) = progress {
                    ui.add(
                        egui::ProgressBar::new(upload_progress).text(
                            RichText::new(format!(
                                "uploading images {:.2}%",
                                (upload_progress * 100.0)
                            ))
                            .monospace(),
                        ),
                    );
                    if ui.button("Cancel upload").clicked() {
                        ctrl.upload_terminate();
                    }
                } else {
                    if let Some(ps) = ctrl.paths_navigator.paths_selector()
                        && egui::CollapsingHeader::new("Select target folder")
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .max_height(300.0)
                                    .show(ui, |ui| {
                                        for opt in &upload_create_state.folder_selection_options {
                                            if ui.button(opt).clicked() {
                                                upload_create_state.target_folder_buffer =
                                                    opt.clone();
                                            }
                                        }
                                    });
                            })
                            .header_response
                            .clicked()
                    {
                        let file_paths = ps.filtered_abs_file_paths();
                        let mut folders: Vec<&str> = vec![];

                        for p in file_paths.iter().flat_map(|p| Path::new(p).parent()) {
                            if let Ok(p) = file_util::path_to_str(p)
                                && !folders.contains(&p)
                            {
                                folders.push(p);
                            }
                        }
                        folders.sort();
                        upload_create_state.folder_selection_options = folders
                            .into_iter()
                            .map(|s| {
                                if s.is_empty() {
                                    ".".to_string()
                                } else {
                                    s.to_owned()
                                }
                            })
                            .collect();
                    }
                    ui.horizontal(|ui| {
                        ui.label("target folder on remote");
                        text_edit_singleline_noselect(
                            ui,
                            &mut upload_create_state.target_folder_buffer,
                            are_tools_active,
                        );
                    });
                    ui.separator();
                    let folder_clicked = ui.button("Upload a local folder").clicked();
                    ui.checkbox(
                        &mut upload_create_state.include_subfolders,
                        "include subfolders",
                    );
                    if folder_clicked && let Some(folder) = rfd::FileDialog::new().pick_folder() {
                        match collect_folder_uploads(
                            &folder,
                            &upload_create_state.target_folder_buffer,
                            upload_create_state.include_subfolders,
                        ) {
                            Ok(files_and_targets) if files_and_targets.is_empty() => {
                                result_upload = ctrl.upload(&[]);
                            }
                            Ok(files_and_targets) => {
                                let n_folders = files_and_targets
                                    .iter()
                                    .map(|(_, t)| t.as_str())
                                    .collect::<HashSet<_>>()
                                    .len();
                                upload_create_state.pending_folder_upload =
                                    Some(PendingFolderUpload {
                                        src_root: folder,
                                        dst_root: upload_create_state.target_folder_buffer.clone(),
                                        n_folders,
                                        files_and_targets,
                                    });
                            }
                            Err(e) => {
                                result_upload = Err(e);
                            }
                        }
                    }
                    ui.separator();
                    if ui.button("Upload a few local files").clicked() {
                        let src_files = rfd::FileDialog::new().pick_files();
                        if let Some(src_files) = src_files {
                            let pairs = pair_with_single_target(
                                &src_files,
                                &upload_create_state.target_folder_buffer,
                            );
                            result_upload = ctrl.upload(&pairs);
                        }
                    }
                    ui.separator();
                    if ui.button("Close").clicked() {
                        upload_create_state.pending_folder_upload = None;
                        upload_create_state.show_new_modal = false;
                    }
                }
            });
    });

    if let Some(pending) = &upload_create_state.pending_folder_upload {
        let n_files = pending.files_and_targets.len();
        let n_folders = pending.n_folders;
        let msg = RichText::new(format!(
            "Upload {n_files} image(s) across {n_folders} folder(s)?\nFrom: {}\nTo:   {}",
            pending.src_root.display(),
            pending.dst_root,
        ))
        .monospace();
        let mut is_open = true;
        let confirmed = confirm_modal(
            ui.ctx(),
            egui::Id::unique("confirm-folder-upload"),
            "Confirm folder upload",
            msg,
            &mut is_open,
        );
        if confirmed {
            if let Some(pending) = upload_create_state.pending_folder_upload.take() {
                result_upload = ctrl.upload(&pending.files_and_targets);
            }
        } else if !is_open {
            upload_create_state.pending_folder_upload = None;
        }
    }

    result_upload
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::{UploadCreateState, collect_folder_uploads, join_target_folder};

    #[test]
    fn test_default_includes_subfolders() {
        assert!(UploadCreateState::default().include_subfolders);
    }

    #[test]
    fn test_join_target_folder() {
        let root = Path::new("src_root");
        assert_eq!(
            join_target_folder("/remote/dst", root, &root.join("img.png")).unwrap(),
            "/remote/dst"
        );
        assert_eq!(
            join_target_folder(
                "/remote/dst",
                root,
                &root.join("a").join("b").join("img.jpg")
            )
            .unwrap(),
            "/remote/dst/a/b"
        );
        assert_eq!(
            join_target_folder("/remote/dst/", root, &root.join("a").join("img.jpg")).unwrap(),
            "/remote/dst/a"
        );
        assert_eq!(
            join_target_folder("/", root, &root.join("a").join("img.jpg")).unwrap(),
            "/a"
        );
        assert_eq!(
            join_target_folder(".", root, &root.join("a").join("img.jpg")).unwrap(),
            "./a"
        );
        assert_eq!(
            join_target_folder(r"C:\dst\imgs", root, &root.join("sub").join("img.png")).unwrap(),
            "C:/dst/imgs/sub"
        );
    }

    #[test]
    fn test_collect_folder_uploads() {
        let base = std::env::temp_dir().join(format!(
            "rvimage_test_collect_recursive_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("sub1/sub2")).unwrap();
        fs::write(base.join("root.png"), b"1").unwrap();
        fs::write(base.join("ignore.txt"), b"x").unwrap();
        fs::write(base.join("sub1/mid.JPG"), b"2").unwrap();
        fs::write(base.join("sub1/notes.json"), b"y").unwrap();
        fs::write(base.join("sub1/sub2/deep.tiff"), b"3").unwrap();

        let recursive = collect_folder_uploads(&base, "/target/base", true).unwrap();
        assert_eq!(
            recursive,
            vec![
                (base.join("root.png"), "/target/base".to_string()),
                (base.join("sub1/mid.JPG"), "/target/base/sub1".to_string()),
                (
                    base.join("sub1/sub2/deep.tiff"),
                    "/target/base/sub1/sub2".to_string()
                ),
            ]
        );

        let top_level = collect_folder_uploads(&base, "/target/base", false).unwrap();
        assert_eq!(
            top_level,
            vec![(base.join("root.png"), "/target/base".to_string())]
        );

        let _ = fs::remove_dir_all(&base);
    }
}
