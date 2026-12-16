use std::path::Path;

use crate::types::{AsyncResultImage, ResultImage};

use rvimage_domain::RvResult;

pub type ImageUploader = Box<dyn FnMut(&Path, &str) -> RvResult<()> + Send + 'static>;

pub trait ReadImageToCache<A> {
    fn read(&self, abs_path: &str) -> ResultImage;
    fn file_info(&self, abs_path: &str) -> RvResult<String>;
    fn ls(&self, abs_folder_path: &str) -> RvResult<Vec<String>>;
    fn new(args: A) -> RvResult<Self>
    where
        Self: Sized;
    fn make_uploader(&self) -> ImageUploader;
}

pub trait Cache<A> {
    /// Triggers downloading the file into the cache if needed, returns its cached path once it is there.
    fn load_into_cache(&mut self, abs_file_path: &str) -> RvResult<Option<String>>;
    fn load_from_cache(
        &mut self,
        selected_file_idx: usize,
        abs_file_paths: &[&str],
    ) -> AsyncResultImage;
    fn load_if_in_cache(
        &mut self,
        selected_file_idx: usize,
        abs_file_paths: &[&str],
    ) -> AsyncResultImage;
    fn ls(&self, abs_folder_path: &str) -> RvResult<Vec<String>>;
    fn new(args: A) -> RvResult<Self>
    where
        Self: Sized;
    fn size_in_mb(&mut self) -> f64;
    fn clear(&mut self) -> RvResult<()>;
    fn toggle_clear_on_close(&mut self);
    fn make_uploader(&self) -> ImageUploader;
}
