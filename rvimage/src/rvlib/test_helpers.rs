use std::{
    fs,
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

use crate::{
    ToolsDataMap, control::Control, defer_file_removal, tracing_setup::init_tracing_for_tests,
};

pub fn get_ctrl() -> Control {
    let mut ctrl = Control::default();
    ctrl.cfg.usr.home_folder = Some(ctrl.cfg.tmpdir().to_string());
    ctrl
}

pub fn tmp_copy(src: &Path) -> PathBuf {
    let tmp_file_stem = src.file_stem().unwrap().to_str().unwrap();
    let tmp_file = get_test_folder().join(format!("tmp-{tmp_file_stem}"));
    tracing::debug!("Copying {src:?} to {tmp_file:?}");
    fs::copy(src, &tmp_file).unwrap();
    tmp_file
}

pub fn get_test_folder() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/test_data")
}
pub fn prj_load(file: &str) -> ToolsDataMap {
    init_tracing_for_tests();
    let mut ctrl = get_ctrl();
    let test_file_src = get_test_folder().join(get_test_folder().join(file));
    let test_file = tmp_copy(&test_file_src);
    defer_file_removal!(&test_file);
    let mut tdm = ctrl.load(test_file.clone()).unwrap();
    let pre_tdm = tdm.clone();
    ctrl.import_annos(&test_file, &mut tdm).unwrap();
    thread::sleep(Duration::from_millis(5));
    assert_eq!(tdm, pre_tdm);
    tdm
}

const RESTTESTSERVER_ADDR: &str = "127.0.0.1:8000";

/// All tests use the same port, hence only one server can run at a time.
static RESTTESTSERVER_LOCK: Mutex<()> = Mutex::new(());

/// Stops the server when dropped.
pub struct RestTestServer {
    pub manifestdir: String,
    child: Child,
    _lock: MutexGuard<'static, ()>,
}
impl Drop for RestTestServer {
    fn drop(&mut self) {
        // The server is a descendant of the spawned shell, `Child::kill` would leave it running.
        let pid = self.child.id();
        let killed = if cfg!(target_os = "windows") {
            Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .output()
        } else {
            Command::new("bash")
                .args(["-c", &format!("kill -KILL -- -{pid}")])
                .output()
        };
        // no panic, since this might be dropped while unwinding
        match killed {
            Ok(out) if out.status.success() => {
                if let Err(e) = self.child.wait() {
                    eprintln!("could not wait for the rest test server, {e}");
                }
            }
            res => eprintln!("could not kill the rest test server, {res:?}"),
        }
        // the next test must not reach this server anymore
        for _ in 0..50 {
            if TcpStream::connect(RESTTESTSERVER_ADDR).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        eprintln!("rest test server still running at {RESTTESTSERVER_ADDR}");
    }
}

pub fn start_resttestserver() -> RestTestServer {
    // a failed test must not affect the others
    let lock = RESTTESTSERVER_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let manifestdir = env!("CARGO_MANIFEST_DIR").replace("\\", "/");
    let child = if cfg!(target_os = "windows") {
        let script_addr = format!("{manifestdir}/resources/test_data/scripts/start_restserver.bat");
        Command::new(script_addr)
            .arg(&manifestdir)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("failed to start FastAPI server")
    } else {
        let script = format!(
            r#"
                export PYTHONPATH=../rvimage-py
                cd {manifestdir}/../rest-testserver
                uv run --no-cache fastapi run run.py&
            "#
        );

        let mut cmd = Command::new("bash");
        // own process group to be able to kill the server with all its parents
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        cmd.arg("-c")
            .arg(script)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("failed to start FastAPI server")
    };
    RestTestServer {
        manifestdir,
        child,
        _lock: lock,
    }
}

/// Polls the rest test server's `/ping` endpoint until it responds or the timeout elapses,
/// so tests don't race a fixed sleep against variable server startup (dependency downloads, binding).
pub fn wait_for_server_ready(base_url: &str) {
    let ping_url = format!("{}/ping", base_url.trim_end_matches('/'));
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .expect("failed to build readiness http client");
    let overall_timeout = Duration::from_secs(120);
    let start = std::time::Instant::now();
    let mut last_err = None;
    while start.elapsed() < overall_timeout {
        match client.get(&ping_url).send() {
            Ok(resp) if resp.status().is_success() => {
                tracing::info!("rest test server ready after {:?}", start.elapsed());
                return;
            }
            Ok(resp) => last_err = Some(format!("status {}", resp.status())),
            Err(e) => last_err = Some(e.to_string()),
        }
        thread::sleep(Duration::from_millis(250));
    }
    panic!(
        "rest test server at {ping_url} not ready within {overall_timeout:?}; last error: {last_err:?}"
    );
}
