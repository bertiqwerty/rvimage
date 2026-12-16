use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
    vec,
};

use crate::{
    cache::{ImageUploader, ReadImageToCache},
    cmd_runner::{NO_ENV, run_cmd},
    image_reader::core::{SUPPORTED_EXTENSIONS, upload_via_bytes},
    types::ResultImage,
};
use azure_core::http::{RequestContent, Url};
use azure_storage_blob::{BlobContainerClient, models::BlobContainerClientListBlobsOptions};
use futures::{TryFutureExt, TryStreamExt};
use rvimage_domain::{RvResult, rverr, to_rv};
use std::sync::{Arc, LazyLock};
use tokio::{runtime::Runtime, time::timeout};

static RT: LazyLock<Runtime> = LazyLock::new(|| Runtime::new().unwrap());

/// Either the whole trimmed content or the value of a line `CONNECTION_STRING = ...`
/// or `AZURE_CONNECTION_STRING = ...`.
fn parse_connection_string(content: &str) -> RvResult<String> {
    let line_with_cs = content.lines().find(|line| {
        let line = line.trim();
        !line.starts_with('#') && (line.to_lowercase().contains("connection_string"))
            || line.to_lowercase().contains("azure_connection_string")
    });
    if let Some(line_with_cs) = line_with_cs {
        line_with_cs
            .split_once('=')
            .map(|(_, cs)| cs.trim().to_string())
            .ok_or(rverr!(
                "cannot parse connection string from line {:?}",
                line_with_cs
            ))
    } else {
        Ok(content.trim().to_string())
    }
}

/// Precedence: fixed `connection_string`, output of `connection_string_cmd`,
/// content of the file at `connection_string_path`.
pub fn make_connection_string(
    cur_prj_path: &Path,
    connection_string_path: &str,
    connection_string: &str,
    connection_string_cmd: &str,
    install_uv: bool,
) -> RvResult<String> {
    if !connection_string.trim().is_empty() {
        Ok(connection_string.trim().to_string())
    } else if !connection_string_cmd.trim().is_empty() {
        let out = run_cmd(
            connection_string_cmd,
            &[],
            cur_prj_path,
            install_uv,
            None,
            NO_ENV,
            None,
        )?;
        parse_connection_string(&out)
    } else {
        let csp = PathBuf::from(connection_string_path);
        let csp = if csp.is_absolute() {
            csp
        } else {
            cur_prj_path
                .parent()
                .expect("current project file cannot be in no parent directory")
                .join(csp)
        };
        parse_connection_string(&fs::read_to_string(&csp).map_err(to_rv)?)
    }
}

#[derive(Clone)]
pub struct AzureConnectionData {
    pub connection_string: String,
    pub container_name: String,
    pub blob_list_timeout_s: u64,
}

async fn blob_list(
    container_client: &BlobContainerClient,
    prefix: &str,
    page_timeout_s: u64,
) -> RvResult<Vec<String>> {
    let mut res = vec![];
    let options = BlobContainerClientListBlobsOptions {
        prefix: (!prefix.is_empty()).then(|| prefix.to_string()),
        ..Default::default()
    };
    let mut stream = container_client.list_blobs(Some(options)).map_err(to_rv)?;
    let mut time = Instant::now();
    while let Some(blob) = timeout(Duration::from_secs(page_timeout_s), stream.try_next())
        .await
        .map_err(|_| {
            rverr!("timeout while listing Azure blobs, waited more than {page_timeout_s} seconds")
        })?
        .map_err(to_rv)?
    {
        if let Some(name) = blob.name
            && SUPPORTED_EXTENSIONS.iter().any(|ext| name.ends_with(*ext))
        {
            res.push(name);
        }
        if time.elapsed().as_millis() >= 1000 {
            let n = res.len();
            tracing::info!("retrieved {n} {} ", if n == 1 { "blob" } else { "blobs" });
            time = Instant::now();
        }
    }
    Ok(res)
}

async fn download_blob(
    container_client: &BlobContainerClient,
    blob_name: &str,
) -> RvResult<Vec<u8>> {
    let blob_client = container_client.blob_client(blob_name);
    let response = blob_client.download(None).await.map_err(to_rv)?;
    let data = response.body.collect().await.map_err(to_rv)?;
    Ok(data.to_vec())
}

/// Build a container URL from either a full SAS URL or a SAS connection string
/// (`BlobEndpoint=...;SharedAccessSignature=...`) combined with the container name.
fn build_container_url(sas: &str, container_name: &str) -> RvResult<Url> {
    let sas = sas.trim();
    // A full SAS URL already points at the container and carries the token.
    if sas.starts_with("http://") || sas.starts_with("https://") {
        return Url::parse(sas).map_err(to_rv);
    }
    let mut blob_endpoint = None;
    let mut account_name = None;
    let mut endpoint_suffix = None;
    let mut protocol = None;
    let mut token = None;
    for part in sas.split(';') {
        // split_once('=') keeps '=' inside the SAS token intact.
        if let Some((key, value)) = part.split_once('=') {
            let value = value.trim();
            match key.trim().to_lowercase().as_str() {
                "blobendpoint" => blob_endpoint = Some(value.trim_end_matches('/').to_string()),
                "accountname" => account_name = Some(value.to_string()),
                "endpointsuffix" => endpoint_suffix = Some(value.to_string()),
                "defaultendpointsprotocol" => protocol = Some(value.to_string()),
                "sharedaccesssignature" => token = Some(value.trim_start_matches('?').to_string()),
                _ => {}
            }
        }
    }
    let endpoint = blob_endpoint.or_else(|| {
        Some(format!(
            "{}://{}.blob.{}",
            protocol.as_deref().unwrap_or("https"),
            account_name?,
            endpoint_suffix.as_deref().unwrap_or("core.windows.net"),
        ))
    });
    let endpoint = endpoint.ok_or_else(|| {
        rverr!("could not determine blob endpoint from Azure SAS connection string")
    })?;
    let token = token.ok_or_else(|| {
        rverr!("could not find SharedAccessSignature in Azure SAS connection string")
    })?;
    Url::parse(&format!("{endpoint}/{container_name}?{token}")).map_err(to_rv)
}

#[derive(Clone)]
pub struct ReadImageFromAzureBlob {
    container_client: Arc<BlobContainerClient>,
    page_timeout_s: u64,
}

impl ReadImageToCache<AzureConnectionData> for ReadImageFromAzureBlob {
    fn new(conn_data: AzureConnectionData) -> RvResult<Self> {
        let container_url =
            build_container_url(&conn_data.connection_string, &conn_data.container_name)?;
        let container_client =
            BlobContainerClient::new(container_url, None, None).map_err(to_rv)?;
        Ok(Self {
            container_client: Arc::new(container_client),
            page_timeout_s: conn_data.blob_list_timeout_s,
        })
    }

    fn read(&self, blob_name: &str) -> ResultImage {
        let blob = RT.block_on(download_blob(&self.container_client, blob_name))?;
        image::load_from_memory(&blob).map_err(to_rv)
    }

    fn ls(&self, prefix: &str) -> RvResult<Vec<String>> {
        RT.block_on(blob_list(
            &self.container_client,
            prefix,
            self.page_timeout_s,
        ))
    }

    fn file_info(&self, _: &str) -> RvResult<String> {
        Err(rverr!("cannot read file info from azure blob"))
    }
    fn make_uploader(&self) -> ImageUploader {
        let client = self.container_client.clone();
        Box::new(
            move |src_file: &Path, target_folder: &str| -> RvResult<()> {
                upload_via_bytes(src_file, target_folder, |buffer, target_path| {
                    RT.block_on(
                        client
                            .blob_client(target_path.strip_prefix("./").unwrap_or(target_path))
                            .upload(RequestContent::from(buffer), None)
                            .map_err(to_rv),
                    )
                    .map(|_| ())
                })
            },
        )
    }
}

#[test]
fn test_make_connection_string() {
    let prj_folder = std::env::temp_dir().join("rvimage_test_make_connection_string");
    fs::create_dir_all(&prj_folder).unwrap();
    let prj_path = prj_folder.join("prj.rvi");
    fs::write(
        prj_folder.join("cs.txt"),
        "# x\nCONNECTION_STRING = fromfile",
    )
    .unwrap();
    let (cmd, script, content) = if cfg!(windows) {
        (
            "cmd /C sas.bat",
            "sas.bat",
            "@echo AZURE_CONNECTION_STRING = fromcmd",
        )
    } else {
        (
            "sh sas.sh",
            "sas.sh",
            "echo AZURE_CONNECTION_STRING = fromcmd",
        )
    };
    fs::write(prj_folder.join(script), content).unwrap();

    let fixed = make_connection_string(&prj_path, "cs.txt", " fixed ", cmd, false);
    let from_cmd = make_connection_string(&prj_path, "cs.txt", "", cmd, false);
    let from_file = make_connection_string(&prj_path, "cs.txt", "", " ", false);
    let failing_cmd =
        make_connection_string(&prj_path, "cs.txt", "", "rvimage-nonexistent-prg", false);
    fs::remove_dir_all(&prj_folder).unwrap();

    assert_eq!(fixed.unwrap(), "fixed");
    assert_eq!(from_cmd.unwrap(), "fromcmd");
    assert_eq!(from_file.unwrap(), "fromfile");
    assert!(failing_cmd.is_err());
}
