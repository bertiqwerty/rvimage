use std::collections::HashMap;

use egui::Ui;

use crate::{
    menu::ui_util::{
        removable_rows, text_edit_multiline, text_edit_singleline, update_numeric_attribute,
    },
    parameters::{ParamMap, ParamVal},
};

pub fn no_more_cols(_: &mut Ui, input_changed: bool, _: usize, _: ParamVal) -> bool {
    input_changed
}
pub const FLOAT_LABEL: &str = "Float";
pub const INT_LABEL: &str = "Int";
pub const TEXT_LABEL: &str = "Text";
pub const BOOL_LABEL: &str = "Bool";
pub fn no_extra_ui(_: &mut Ui) {}
/// `extra_ui` is shown at the top of the menu. `category` shows a field for the category of the
/// new parameter if passed.
pub fn add_parameter_menu<'a>(
    ui: &mut Ui,
    mut new_param_name: String,
    mut new_param_val: ParamVal,
    mut existing_param_names: impl Iterator<Item = &'a String>,
    extra_ui: impl FnOnce(&mut Ui),
    category: Option<&mut String>,
    are_tools_active: &mut bool,
) -> (String, ParamVal, bool) {
    let mut added = false;
    egui::CollapsingHeader::new("Add parameter").show(ui, |ui| {
        extra_ui(ui);
        if let Some(category) = category {
            ui.horizontal(|ui| {
                ui.label("Category");
                text_edit_singleline(ui, category, are_tools_active).on_hover_text(
                    "path of the category with nested categories separated by '/', e.g., \
                     'cat/sub', empty for no category, also used for parameters parsed from a \
                     string",
                );
            });
        }
        ui.horizontal(|ui| {
            egui::ComboBox::from_label("")
                .selected_text(format!(
                    "{:?}",
                    match new_param_val {
                        ParamVal::Float(_) => FLOAT_LABEL,
                        ParamVal::Int(_) => INT_LABEL,
                        ParamVal::Str(_) => TEXT_LABEL,
                        ParamVal::Bool(_) => BOOL_LABEL,
                    }
                ))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut new_param_val, ParamVal::Float(None), FLOAT_LABEL);
                    ui.selectable_value(&mut new_param_val, ParamVal::Int(None), INT_LABEL);
                    ui.selectable_value(
                        &mut new_param_val,
                        ParamVal::Str(String::new()),
                        TEXT_LABEL,
                    );
                    ui.selectable_value(&mut new_param_val, ParamVal::Bool(false), BOOL_LABEL);
                });
        });
        ui.horizontal(|ui| {
            ui.label("Name");
            text_edit_singleline(ui, &mut new_param_name, are_tools_active);
        });
        if ui.button("add").clicked() {
            if existing_param_names.any(|pm| pm == &new_param_name) {
                tracing::error!(
                    "attribute {:?} already exists, we do not re-create it",
                    new_param_name
                );
                added = false;
            } else {
                // only case where we add a new attribute and hence return true
                added = true;
            }
        } else {
            added = false;
        }
    });
    (new_param_name, new_param_val, added)
}
pub fn parammap_from_strtypes(
    ui: &mut Ui,
    strtype_buffer: &mut String,
    are_tools_active: &mut bool,
) -> Option<ParamMap> {
    let mut outmap = None;
    egui::CollapsingHeader::new("Parse string").show(ui, |ui| {
        egui::ScrollArea::vertical()
            .max_height(400.0)
            .show(ui, |ui| {
                text_edit_multiline(ui, strtype_buffer, are_tools_active);
            });
        if ui.button("Parse into parameters").clicked() {
            outmap = Some(ParamMap::from(strtype_buffer.as_str()));
        }
    });
    outmap
}
pub fn add_buffer_sorted(
    param_map: &ParamMap,
    new_name_buffer: &String,
    new_value_buffer: String,
    value_buffers: &mut Vec<String>,
) {
    let insert_idx = param_map
        .keys()
        .enumerate()
        .find(|(_, key)| key > &new_name_buffer)
        .map(|(idx, _)| idx);
    if let Some(insert_idx) = insert_idx {
        value_buffers.insert(insert_idx, new_value_buffer);
    } else {
        value_buffers.push(new_value_buffer);
    }
}

#[derive(Default)]
pub enum ExistingParamMenuAction {
    Rename(usize),
    Remove(usize),
    #[default]
    None,
}

/// Renaming to an empty or already existing name would lose a parameter value.
fn is_rename_allowed(param_map: &ParamMap, from_name: &str, to_name: &str) -> bool {
    if to_name.trim().is_empty() {
        tracing::warn!("Cannot rename {from_name}, the new name is empty.");
        false
    } else if param_map.contains(to_name) {
        tracing::warn!("Cannot rename {from_name} to {to_name}. {to_name} already exists.");
        false
    } else {
        true
    }
}

#[derive(Default)]
pub struct ExistingParamMenuResult {
    pub action: ExistingParamMenuAction,
    pub buffers: Vec<String>,
    pub has_value_changed: bool,
    pub param_map: ParamMap,
}
impl ExistingParamMenuResult {
    pub fn apply(
        self,
        param_map: &mut ParamMap,
        param_value_buffers: &mut Vec<String>,
        new_param_name_buffer: &String,
    ) {
        *param_map = self.param_map;
        *param_value_buffers = self.buffers;
        match self.action {
            ExistingParamMenuAction::Remove(idx) => {
                let name = param_map.keys().nth(idx).cloned();
                if let Some(name) = name {
                    param_map.remove(&name);
                    param_value_buffers.remove(idx);
                }
            }
            ExistingParamMenuAction::Rename(idx) => {
                let name = param_map.keys().nth(idx).cloned();
                if let Some(name) = name
                    && is_rename_allowed(param_map, &name, new_param_name_buffer)
                {
                    let value = param_map.remove(&name).unwrap();
                    let value_buffer = param_value_buffers.remove(idx);
                    add_buffer_sorted(
                        param_map,
                        new_param_name_buffer,
                        value_buffer,
                        param_value_buffers,
                    );
                    param_map.insert(new_param_name_buffer.to_string(), value);
                }
            }
            ExistingParamMenuAction::None => (),
        };
    }
    /// Like [`Self::apply`] but for value buffers keyed by parameter name.
    pub fn apply_to_named_buffers(
        self,
        param_map: &mut ParamMap,
        param_value_buffers: &mut HashMap<String, String>,
        new_param_name_buffer: &str,
    ) {
        let names = self.param_map.keys().cloned().collect::<Vec<_>>();
        *param_value_buffers = names.iter().cloned().zip(self.buffers).collect();
        *param_map = self.param_map;
        match self.action {
            ExistingParamMenuAction::Remove(idx) => {
                if let Some(name) = names.get(idx) {
                    param_map.remove(name);
                    param_value_buffers.remove(name);
                }
            }
            ExistingParamMenuAction::Rename(idx) => {
                if let Some(name) = names.get(idx)
                    && is_rename_allowed(param_map, name, new_param_name_buffer)
                    && let Some(value) = param_map.remove(name)
                {
                    if let Some(value_buffer) = param_value_buffers.remove(name) {
                        param_value_buffers.insert(new_param_name_buffer.to_string(), value_buffer);
                    }
                    param_map.insert(new_param_name_buffer.to_string(), value);
                }
            }
            ExistingParamMenuAction::None => (),
        };
    }
}

/// Makes the buffers contain exactly the parameters of `param_map`. Missing buffers are
/// initialized from the parameter values, since an empty numeric buffer resets the value.
pub fn sync_named_buffers(param_map: &ParamMap, param_value_buffers: &mut HashMap<String, String>) {
    param_value_buffers.retain(|name, _| param_map.contains(name));
    for (name, val) in param_map.iter() {
        param_value_buffers
            .entry(name.clone())
            .or_insert_with(|| val.to_string());
    }
}

/// Buffers in the order of `param_map` as expected by [`existing_params_menu`].
pub fn take_named_buffers(
    param_map: &ParamMap,
    param_value_buffers: &mut HashMap<String, String>,
) -> Vec<String> {
    sync_named_buffers(param_map, param_value_buffers);
    param_map
        .keys()
        .map(|name| param_value_buffers.remove(name).unwrap_or_default())
        .collect()
}

pub fn existing_params_menu(
    ui: &mut Ui,
    mut attr_map: ParamMap,
    are_tools_active: &mut bool,
    mut more_cols: impl FnMut(&mut Ui, bool, usize, ParamVal) -> bool,
    mut param_value_buffers: Vec<String>,
) -> ExistingParamMenuResult {
    let mut result = ExistingParamMenuResult::default();
    let n_attrs = attr_map.len();
    egui::Grid::new("attributes_grid")
        .num_columns(4)
        .show(ui, |ui| {
            let to_be_removed = removable_rows(ui, n_attrs, |ui, idx_row| {
                let attr_name = attr_map
                    .keys()
                    .nth(idx_row)
                    .unwrap_or_else(|| {
                        panic!("BUG! could not find idx {idx_row} in params of {attr_map:?}")
                    })
                    .clone();
                if let Some(param_buffer) = param_value_buffers.get_mut(idx_row) {
                    ui.label(&attr_name);
                    let mut input_changed = false;
                    match attr_map.get_mut(&attr_name) {
                        Some(ParamVal::Bool(b)) => {
                            if ui.checkbox(b, "").changed() {
                                input_changed = true;
                            }
                        }
                        Some(ParamVal::Float(x)) => {
                            input_changed = update_numeric_attribute(
                                ui,
                                are_tools_active,
                                x,
                                FLOAT_LABEL,
                                param_buffer,
                            );
                        }
                        Some(ParamVal::Int(x)) => {
                            input_changed = update_numeric_attribute(
                                ui,
                                are_tools_active,
                                x,
                                INT_LABEL,
                                param_buffer,
                            );
                        }
                        Some(ParamVal::Str(s)) => {
                            input_changed = text_edit_singleline(ui, s, are_tools_active)
                                .on_hover_text(TEXT_LABEL)
                                .changed();
                        }
                        None => {
                            tracing::warn!("attr_map does not contain {attr_name}");
                        }
                    }
                    if let Some(attr_val) = attr_map.get(&attr_name)
                        && more_cols(ui, input_changed, idx_row, attr_val.clone())
                    {
                        result.has_value_changed = true;
                    }

                    let tip = "to whatever is written in the add-text-field above";
                    if ui.button("rename").on_hover_text(tip).clicked() {
                        result.action = ExistingParamMenuAction::Rename(idx_row);
                        result.has_value_changed = true;
                    }
                    ui.end_row();
                }
            });
            result.buffers = param_value_buffers;
            if let Some(tbr) = to_be_removed {
                result.action = ExistingParamMenuAction::Remove(tbr);
            }
        });
    for (name, val) in attr_map.iter_mut() {
        if let ParamVal::Str(s) = val {
            egui::CollapsingHeader::new(format!("Edit {name}")).show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let input_changed = text_edit_multiline(ui, s, are_tools_active)
                        .on_hover_text(TEXT_LABEL)
                        .changed();
                    if input_changed {
                        result.has_value_changed = true;
                    }
                });
            });
        }
    }
    result.param_map = attr_map;
    result
}

#[test]
fn test_rename_rejects_empty_and_existing_names() {
    let reference = ParamMap::from([
        ("a".to_string(), ParamVal::from(1)),
        ("b".to_string(), ParamVal::from(2)),
    ]);
    let make_result = || ExistingParamMenuResult {
        action: ExistingParamMenuAction::Rename(0),
        buffers: vec!["1".to_string(), "2".to_string()],
        has_value_changed: true,
        param_map: reference.clone(),
    };
    for new_name in ["b", "", "  "] {
        let mut param_map = ParamMap::new();
        let mut buffers = vec![];
        make_result().apply(&mut param_map, &mut buffers, &new_name.to_string());
        assert_eq!(param_map, reference);
        assert_eq!(buffers, vec!["1", "2"]);

        let mut param_map = ParamMap::new();
        let mut named_buffers = HashMap::new();
        make_result().apply_to_named_buffers(&mut param_map, &mut named_buffers, new_name);
        assert_eq!(param_map, reference);
        assert_eq!(
            named_buffers,
            HashMap::from([
                ("a".to_string(), "1".to_string()),
                ("b".to_string(), "2".to_string()),
            ])
        );
    }
}

#[test]
fn test_add_buffer_sorted() {
    let mut param_map = ParamMap::new();
    let mut value_buffers = Vec::new();
    add_buffer_sorted(
        &param_map,
        &"b".to_string(),
        "2".to_string(),
        &mut value_buffers,
    );
    param_map.insert("b".to_string(), ParamVal::from(2));
    add_buffer_sorted(
        &param_map,
        &"a".to_string(),
        "1".to_string(),
        &mut value_buffers,
    );
    param_map.insert("a".to_string(), ParamVal::from(1));
    add_buffer_sorted(
        &param_map,
        &"c".to_string(),
        "3".to_string(),
        &mut value_buffers,
    );
    param_map.insert("c".to_string(), ParamVal::from(3));
    assert_eq!(
        value_buffers,
        vec!["1".to_string(), "2".to_string(), "3".to_string()]
    );
}

#[test]
fn test_named_buffers() {
    let mut param_map = ParamMap::from([
        ("a".to_string(), ParamVal::from(1)),
        ("b".to_string(), ParamVal::Float(None)),
        ("c".to_string(), ParamVal::from(2.5)),
    ]);
    let mut buffers = HashMap::from([("stale".to_string(), "x".to_string())]);
    let taken = take_named_buffers(&param_map, &mut buffers);
    // missing buffers are initialized from the values, otherwise numbers would be reset
    assert_eq!(taken, vec!["1", "", "2.5"]);

    let mut result = ExistingParamMenuResult {
        action: ExistingParamMenuAction::Rename(0),
        buffers: taken.clone(),
        has_value_changed: true,
        param_map: param_map.clone(),
    };
    result.apply_to_named_buffers(&mut param_map, &mut buffers, "z");
    assert_eq!(param_map.keys().collect::<Vec<_>>(), vec!["b", "c", "z"]);
    assert_eq!(param_map.get("z"), Some(&ParamVal::from(1)));
    assert_eq!(
        buffers,
        HashMap::from([
            ("b".to_string(), "".to_string()),
            ("c".to_string(), "2.5".to_string()),
            ("z".to_string(), "1".to_string()),
        ])
    );

    let taken = take_named_buffers(&param_map, &mut buffers);
    result = ExistingParamMenuResult {
        action: ExistingParamMenuAction::Remove(1),
        buffers: taken,
        has_value_changed: true,
        param_map: param_map.clone(),
    };
    result.apply_to_named_buffers(&mut param_map, &mut buffers, "");
    assert_eq!(param_map.keys().collect::<Vec<_>>(), vec!["b", "z"]);
    assert_eq!(
        buffers,
        HashMap::from([
            ("b".to_string(), "".to_string()),
            ("z".to_string(), "1".to_string()),
        ])
    );
}
