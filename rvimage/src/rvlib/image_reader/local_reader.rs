use std::path::Path;

use walkdir::WalkDir;

use crate::{
    cache::{ImageUploader, ReadImageToCache},
    file_util, image_util,
    types::ResultImage,
};

use super::core::{CloneDummy, SUPPORTED_EXTENSIONS};
use rvimage_domain::{RvResult, rverr, to_rv};

fn read_image_paths(path: &str) -> RvResult<Vec<String>> {
    WalkDir::new(path)
        .into_iter()
        .map(|p| p.map_err(to_rv))
        .filter(|p| match p {
            Err(_) => true,
            Ok(p_) => match p_.path().extension() {
                Some(ext) => SUPPORTED_EXTENSIONS
                    .iter()
                    .any(|sup_ext| Some(&sup_ext[1..]) == ext.to_str()),
                None => false,
            },
        })
        .map(|p| Ok(file_util::path_to_str(p?.path())?.replace('\\', "/")))
        .collect::<RvResult<Vec<String>>>()
}

#[derive(Clone, Debug)]
pub struct ReadImageFromPath;
impl ReadImageToCache<CloneDummy> for ReadImageFromPath {
    fn new(_: CloneDummy) -> RvResult<Self> {
        Ok(Self {})
    }
    fn read(&self, path: &str) -> ResultImage {
        image_util::read_image(path)
    }
    fn ls(&self, folder_path: &str) -> RvResult<Vec<String>> {
        let image_paths = read_image_paths(folder_path)?;
        Ok(image_paths)
    }
    fn file_info(&self, path: &str) -> RvResult<String> {
        Ok(file_util::local_file_info(path))
    }
    fn make_uploader(&self) -> ImageUploader {
        Box::new(|src_file: &Path, target_folder: &str| -> RvResult<()> {
            let filename = file_util::to_name_str(src_file)?;
            let target_dir = Path::new(target_folder);
            std::fs::create_dir_all(target_dir).map_err(to_rv)?;
            let dst_file = target_dir.join(filename);
            if let (Ok(src_canon), Ok(dst_canon)) =
                (src_file.canonicalize(), dst_file.canonicalize())
                && src_canon == dst_canon
            {
                return Err(rverr!("source and target file are identical: {src_file:?}"));
            }
            std::fs::copy(src_file, dst_file).map_err(to_rv)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::ReadImageFromPath;
    use crate::{cache::ReadImageToCache, image_reader::core::CloneDummy};

    #[test]
    fn test_local_uploader_creates_subfolders() {
        let base = std::env::temp_dir().join(format!(
            "rvimage_test_local_uploader_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(src.join("sub/deep")).unwrap();
        let f1 = src.join("a.png");
        let f2 = src.join("sub/b.jpg");
        let f3 = src.join("sub/deep/c.tif");
        fs::write(&f1, b"img1").unwrap();
        fs::write(&f2, b"img2").unwrap();
        fs::write(&f3, b"img3").unwrap();

        let reader = ReadImageFromPath::new(CloneDummy).unwrap();
        let mut uploader = reader.make_uploader();

        uploader(&f1, dst.to_str().unwrap()).unwrap();
        uploader(&f2, dst.join("sub").to_str().unwrap()).unwrap();
        uploader(&f3, dst.join("sub/deep").to_str().unwrap()).unwrap();

        assert_eq!(fs::read(dst.join("a.png")).unwrap(), b"img1");
        assert_eq!(fs::read(dst.join("sub/b.jpg")).unwrap(), b"img2");
        assert_eq!(fs::read(dst.join("sub/deep/c.tif")).unwrap(), b"img3");

        // Self-copy is rejected rather than truncating the source file
        assert!(uploader(&f1, src.to_str().unwrap()).is_err());
        assert_eq!(fs::read(&f1).unwrap(), b"img1");

        let _ = fs::remove_dir_all(&base);
    }
}
