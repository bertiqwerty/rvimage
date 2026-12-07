use serde::{Deserialize, Serialize};

use crate::parameters::{CategorizedParamMap, ParamVal};

#[cfg(test)]
use crate::parameters::UNCATEGORIZED;

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq)]
pub struct WandManyMessage {
    pub comment: String,
    pub response: Option<String>,
    pub success_assessment: Option<u8>,
}
impl WandManyMessage {
    pub fn from_comment(cmt: String) -> Self {
        Self {
            comment: cmt,
            response: None,
            success_assessment: None,
        }
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct WandManyData {
    pub messages: Vec<WandManyMessage>,
    pub artifact_links: Vec<(usize, String)>,
    pub subfolders_to_exclude: Vec<String>,
    // flat parameter maps of older project files are loaded as uncategorized
    pub param_map: CategorizedParamMap,

    pub new_param_name_buffer: String,
    pub strtypes_buffer: String,
    pub new_param_val_buffer: ParamVal,
    #[serde(skip)]
    pub is_wandmany_running: bool,
    #[serde(skip)]
    pub is_loading_params: bool,
    #[serde(default)]
    pub send_selected_image: bool,

    // will be persisted in the user cfg
    #[serde(skip)]
    pub wandmany_headers: Option<String>,
}

#[test]
fn test_deserialize_with_legacy_value_buffers() {
    let json = r#"{
        "messages": [],
        "artifact_links": [],
        "subfolders_to_exclude": [],
        "param_map": {"a": {"Int": 3}},
        "param_value_buffers": ["3"],
        "new_param_name_buffer": "",
        "strtypes_buffer": "",
        "new_param_val_buffer": {"Int": null}
    }"#;
    let data: WandManyData = serde_json::from_str(json).unwrap();
    assert_eq!(
        data.param_map.get(UNCATEGORIZED).and_then(|pm| pm.get("a")),
        Some(&ParamVal::from(3))
    );
}
