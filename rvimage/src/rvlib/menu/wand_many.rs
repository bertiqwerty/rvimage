use egui::Ui;
use std::{
    collections::{BTreeMap, HashMap},
    mem,
};

use crate::{
    cfg::WandManyCfg,
    file_util::PathPair,
    menu::{
        main::WandManyMenuBuffers,
        params_menu::{
            ExistingParamMenuAction, add_parameter_menu, existing_params_menu, no_more_cols,
            parammap_from_strtypes, take_named_buffers,
        },
        ui_util::{
            button_confirmed, process_number, removable_rows, slider, text_edit_multiline,
            text_edit_singleline,
        },
    },
    parameters::{CATEGORY_SEPARATOR, CategorizedParamMap, normalize_category_path},
    paths_selector::PathsSelector,
    result::trace_ok_err,
    wand_many::{WandManyData, WandManyMessage},
};

/// Shows the parameters of `params` followed by a collapsible section per sub-category.
/// `path` is the category path of `params` and the key of its value buffers.
fn categorized_params_menu(
    ui: &mut Ui,
    params: CategorizedParamMap,
    path: &str,
    value_buffers: &mut HashMap<String, HashMap<String, String>>,
    new_param_name: &str,
    are_tools_active: &mut bool,
) -> CategorizedParamMap {
    let (mut level_params, categories) = params.into_parts();
    if !level_params.is_empty() {
        let level_buffers = value_buffers.entry(path.to_string()).or_default();
        let taken_buffers = take_named_buffers(&level_params, level_buffers);
        let mut res = existing_params_menu(
            ui,
            mem::take(&mut level_params),
            are_tools_active,
            no_more_cols,
            taken_buffers,
        );
        if matches!(res.action, ExistingParamMenuAction::Rename(_))
            && categories.contains_key(new_param_name)
        {
            tracing::warn!("Cannot rename to {new_param_name}, it is a category.");
            res.action = ExistingParamMenuAction::None;
        }
        res.apply_to_named_buffers(&mut level_params, level_buffers, new_param_name);
    }
    let mut new_categories = BTreeMap::new();
    for (name, category) in categories {
        let sub_path = if path.is_empty() {
            name.clone()
        } else {
            format!("{path}{CATEGORY_SEPARATOR}{name}")
        };
        let mut category = Some(category);
        egui::CollapsingHeader::new(&name)
            .id_salt(("wand_param_category", &sub_path))
            .default_open(true)
            .show(ui, |ui| {
                if let Some(c) = category.take() {
                    category = Some(categorized_params_menu(
                        ui,
                        c,
                        &sub_path,
                        value_buffers,
                        new_param_name,
                        are_tools_active,
                    ));
                }
            });
        if let Some(category) = category {
            new_categories.insert(name, category);
        }
    }
    let mut result = CategorizedParamMap::from_parts(level_params, new_categories);
    result.remove_empty_categories();
    result
}

pub fn predict_button(
    ui: &mut Ui,
    data: &WandManyData,
    paths_selector: Option<&PathsSelector>,
) -> Option<WandManyMenuResult> {
    if data.is_wandmany_running {
        ui.horizontal(|ui| {
            let clicked = button_confirmed(
                ui,
                "Cancel Prediction",
                "Cancel Prediction",
                "Cancel running prediction",
            );
            ui.spinner();
            clicked.then_some(WandManyMenuResult::Cancel)
        })
        .inner
    } else if ui.button("Predict").clicked() {
        Some(
            predict(paths_selector, data)
                .map(WandManyMenuResult::Submit)
                .unwrap_or(WandManyMenuResult::Nothing),
        )
    } else {
        None
    }
}

pub fn predict(
    paths_selector: Option<&PathsSelector>,
    data: &WandManyData,
) -> Option<(Vec<PathPair>, Vec<String>)> {
    let files = paths_selector.map(|ps| {
        ps.filtered_file_paths()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>()
    });
    if let Some(files) = files {
        let subfolders_to_exclude = data.subfolders_to_exclude.clone();
        Some((files.clone(), subfolders_to_exclude))
    } else {
        tracing::warn!("No files selected to submit to wand annotator");
        None
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum WandManyMenuResult {
    Submit((Vec<PathPair>, Vec<String>)),
    // whether to merge into the current parameters instead of replacing them
    RequestParams(bool),
    #[default]
    Nothing,
    Cancel,
}

// use a struct to enforce named arguments for the identical-type-args
// to be passed to `wand_many_menu`
pub struct WandManySwitches<'a> {
    pub are_tools_active: &'a mut bool,
    pub show_wandmany: &'a mut bool,
}

pub fn wand_many_menu<'a>(
    ui: &mut Ui,
    data: &mut WandManyData,
    cfg: &mut WandManyCfg,
    switches: WandManySwitches<'a>,
    buffers: &mut WandManyMenuBuffers,
    paths_selector: Option<&PathsSelector>,
    wand_many_headers: &mut Option<String>,
) -> WandManyMenuResult {
    let mut to_submit = WandManyMenuResult::Nothing;
    let mut assess_tmp = data
        .messages
        .iter()
        .last()
        .and_then(|msg| msg.success_assessment);
    egui::Window::new("Wand Prediction")
        .open(switches.show_wandmany)
        .show(ui.ctx(), |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("Apply wand to annotate filtered files");
                let len_msgs = data.messages.len();
                let mut idx_to_remove = None;
                egui::CollapsingHeader::new("Parameters").show(ui, |ui| {
                    let category = normalize_category_path(&buffers.param_category);
                    let is_loading_params = data.is_loading_params;
                    let to_submit = &mut to_submit;
                    let server_ui = |ui: &mut Ui| {
                        ui.horizontal(|ui| {
                            if is_loading_params {
                                ui.spinner();
                                ui.label("loading parameters from server...");
                            } else {
                                if ui
                                    .button("Merge from server")
                                    .on_hover_text("server settings below")
                                    .clicked()
                                {
                                    *to_submit = WandManyMenuResult::RequestParams(true);
                                }
                                if ui
                                    .button("Replace from server")
                                    .on_hover_text("server settings below")
                                    .clicked()
                                {
                                    *to_submit = WandManyMenuResult::RequestParams(false);
                                }
                            }
                        });
                    };
                    let mut new_param_name = mem::take(&mut data.new_param_name_buffer);
                    let mut new_param_val = mem::take(&mut data.new_param_val_buffer);
                    let add_param;
                    (new_param_name, new_param_val, add_param) = add_parameter_menu(
                        ui,
                        new_param_name,
                        new_param_val,
                        data.param_map
                            .get(&category)
                            .into_iter()
                            .flat_map(|pm| pm.keys()),
                        server_ui,
                        Some(&mut buffers.param_category),
                        switches.are_tools_active,
                    );
                    if add_param {
                        tracing::info!("Adding parameter {new_param_name} to '{category}'");
                        trace_ok_err(data.param_map.insert(
                            &category,
                            new_param_name,
                            new_param_val,
                        ));
                    } else {
                        data.new_param_name_buffer = new_param_name;
                        data.new_param_val_buffer = new_param_val;
                    }
                    if let Some(pmap) = parammap_from_strtypes(
                        ui,
                        &mut data.strtypes_buffer,
                        switches.are_tools_active,
                    ) {
                        tracing::info!("new parameters of '{category}' {pmap:?}");
                        buffers.param_value_buffers.remove(&category);
                        trace_ok_err(data.param_map.set_params(&category, pmap));
                    }
                    data.param_map = categorized_params_menu(
                        ui,
                        mem::take(&mut data.param_map),
                        "",
                        &mut buffers.param_value_buffers,
                        &data.new_param_name_buffer,
                        switches.are_tools_active,
                    );
                    buffers
                        .param_value_buffers
                        .retain(|path, _| data.param_map.get(path).is_some());
                });
                ui.separator();
                egui::CollapsingHeader::new("Comments").show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(300.0)
                        .show(ui, |ui| {
                            idx_to_remove = removable_rows(ui, len_msgs, |ui, idx| {
                                if let Some(msg) = data.messages.get(idx) {
                                    let mut job = egui::text::LayoutJob {
                                        halign: egui::Align::RIGHT,
                                        ..Default::default()
                                    };
                                    job.append(
                                        &msg.comment,
                                        0.0,
                                        egui::TextFormat {
                                            italics: true,
                                            ..Default::default()
                                        },
                                    );
                                    ui.label(job);
                                    if let Some(response) = &msg.response {
                                        egui::CollapsingHeader::new("Response").id_salt(idx).show(
                                            ui,
                                            |ui| {
                                                ui.label(response);
                                            },
                                        );
                                        if idx < len_msgs.saturating_sub(1) {
                                            ui.label(
                                                msg.success_assessment
                                                    .map(|a| format!("assessment {a}"))
                                                    .unwrap_or("".to_string()),
                                            );
                                        } else {
                                            let mut assess_checkbx = assess_tmp.is_some();

                                            if ui
                                                .checkbox(&mut assess_checkbx, "assess result")
                                                .clicked()
                                            {
                                                if assess_checkbx {
                                                    assess_tmp = Some(50);
                                                } else {
                                                    assess_tmp = None;
                                                }
                                            }
                                            if let Some(assess) = assess_tmp.as_mut() {
                                                slider(
                                                    ui,
                                                    switches.are_tools_active,
                                                    assess,
                                                    0..=100,
                                                    "assess result",
                                                );
                                            }
                                        }
                                    }
                                }
                                ui.separator();
                            });
                        });
                    if let Some(idx) = idx_to_remove {
                        data.messages.remove(idx);
                    }
                    if let Some(assess_last) = data.messages.iter_mut().last() {
                        assess_last.success_assessment = assess_tmp;
                    }

                    text_edit_multiline(ui, &mut buffers.comment, switches.are_tools_active);

                    ui.horizontal(|ui| {
                        if ui.button("Add comment").clicked() && !buffers.comment.trim().is_empty()
                        {
                            data.messages.push(WandManyMessage::from_comment(mem::take(
                                &mut buffers.comment,
                            )));
                        }
                        if ui.button("Clear").clicked() {
                            data.messages.clear();
                        }
                    });
                });
                ui.separator();
                egui::CollapsingHeader::new("Folders to exclude").show(ui, |ui| {
                    text_edit_singleline(ui, &mut buffers.exclfolder, switches.are_tools_active);
                    if ui.button("Add folder to exclude").clicked()
                        && !buffers.exclfolder.trim().is_empty()
                    {
                        data.subfolders_to_exclude
                            .push(mem::take(&mut buffers.exclfolder))
                    }

                    let n_folders = data.subfolders_to_exclude.len();
                    ui.separator();
                    if n_folders > 0 {
                        ui.label("Folders to exclude");
                        let mut idx_remove = None;
                        egui::Grid::new("label_grid").num_columns(2).show(ui, |ui| {
                            idx_remove = removable_rows(ui, n_folders, |ui, idx| {
                                if let Some(folder) = data.subfolders_to_exclude.get(idx) {
                                    ui.label(folder);
                                    ui.end_row();
                                }
                            });
                        });
                        if let Some(idx) = idx_remove {
                            data.subfolders_to_exclude.remove(idx);
                        }
                    }
                });
                ui.separator();
                egui::CollapsingHeader::new("Server settings").show(ui, |ui| {
                    text_edit_singleline(ui, &mut cfg.url, switches.are_tools_active)
                        .on_hover_text("url");

                    let mut tmp_header = wand_many_headers
                        .as_mut()
                        .map(mem::take)
                        .unwrap_or_default();
                    let msg = "headers, either authorization string or json";
                    text_edit_singleline(ui, &mut tmp_header, switches.are_tools_active)
                        .on_hover_text(msg);
                    if !tmp_header.is_empty() {
                        *wand_many_headers = Some(tmp_header);
                    }

                    let msg =
                        "header command on each request, e.g., 'uv run token.py', relative to prj-file";
                    text_edit_singleline(ui, &mut cfg.headers_cmd, switches.are_tools_active)
                        .on_hover_text(msg);

                    ui.checkbox(&mut cfg.install_uv, "install uv if missing")
                        .on_hover_text("only applies if the headers command starts with 'uv'");
                    let timeout_label = "timeout (s)";
                    if buffers.timeout.is_empty() {
                        buffers.timeout = cfg.timeout_s.to_string();
                    }
                    if let (has_changed, Some(timeout)) = process_number(
                        ui,
                        switches.are_tools_active,
                        timeout_label,
                        &mut buffers.timeout,
                    ) && has_changed
                    {
                        cfg.timeout_s = timeout;
                    }
                });
                ui.separator();
                ui.checkbox(&mut data.send_selected_image, "Send selected image");
                if let Some(to_submit_) = predict_button(ui, data, paths_selector) {
                    to_submit = to_submit_;
                }
            });
        });
    to_submit
}
