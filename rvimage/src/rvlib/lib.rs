#![allow(clippy::cast_precision_loss)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::cast_sign_loss)]
#![warn(clippy::indexing_slicing)]

mod augmentation;
mod autosave;
mod cache;
pub mod cfg;
pub mod cmd_runner;
pub mod control;
mod drawme;
mod egui_mappers;
mod events;
pub mod file_util;
pub mod history;
pub mod httpserver;
mod image_reader;
pub mod image_util;
pub mod main_loop;
pub mod menu;
mod meta_data;
mod parameters;
mod paths_selector;
mod rest_data;
pub mod result;
mod sort_params;
mod ssh;
pub mod test_helpers;
mod threadpool;
pub mod tools;
mod tools_data;
pub mod tracing_setup;
mod types;
mod util;
pub mod view;
mod wand_many;
mod wand_util;
pub mod world;
pub use drawme::{
    Annotation, BboxAnnotation, BrushAnnotation, Stroke, ThumbViews, UpdateImage, UpdatePermAnnos,
    UpdateThumbImages, UpdateTmpAnno, UpdateView, UpdateZoomBox,
};
pub use egui_mappers::{LastSensedBtns, map_key, map_key_events, map_mouse_events};
pub use events::{Event, Events, KeyCode, ZoomAmount};
pub use file_util::get_test_folder;
pub use main_loop::MainEventLoop;
pub use meta_data::MetaData;
pub use rvimage_domain::{
    BbI, BrushLine, GeoFig, Line, Polygon, ShapeI, bresenham_iter, color_with_intensity,
};
pub use tools_data::{
    InstanceAnnotate, InstanceLabelDisplay, Rot90ToolData, ToolsDataMap,
    coco_io::{read_coco, to_per_file_crowd, write_coco},
};
pub use types::{ImageMeta, ViewMetaPair};
pub use util::Defer;
