use crate::{cfg::get_log_folder, file_util::DEFAULT_HOMEDIR};
use backtrace::Backtrace;
use std::{
    cell::RefCell,
    collections::VecDeque,
    io,
    sync::{LazyLock, Mutex},
};
use tracing::{Level, Metadata};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{
    fmt::{
        Layer,
        writer::{MakeWriter, MakeWriterExt},
    },
    prelude::*,
};

thread_local! {
    pub static BACKTRACE: RefCell<Option<Backtrace>> = const { RefCell::new(None) };
}

const MAX_GUI_LOG_LINES: usize = 500;
static GUI_LOG: LazyLock<Mutex<VecDeque<GuiLogLine>>> = LazyLock::new(Mutex::default);

#[derive(Clone, Debug)]
pub struct GuiLogLine {
    pub level: Level,
    pub text: String,
}

/// Gives access to the last log lines to show them in the GUI.
pub fn with_gui_log<R>(f: impl FnOnce(&VecDeque<GuiLogLine>) -> R) -> R {
    match GUI_LOG.lock() {
        Ok(lines) => f(&lines),
        Err(poisoned) => f(&poisoned.into_inner()),
    }
}

// created per event to know the level of the written lines
struct GuiLogWriter {
    level: Level,
}
impl io::Write for GuiLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        let mut lines = match GUI_LOG.lock() {
            Ok(lines) => lines,
            Err(poisoned) => poisoned.into_inner(),
        };
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            if lines.len() == MAX_GUI_LOG_LINES {
                lines.pop_front();
            }
            lines.push_back(GuiLogLine {
                level: self.level,
                text: line.to_string(),
            });
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
struct MakeGuiLogWriter;
impl<'a> MakeWriter<'a> for MakeGuiLogWriter {
    type Writer = GuiLogWriter;
    fn make_writer(&'a self) -> Self::Writer {
        GuiLogWriter { level: Level::INFO }
    }
    fn make_writer_for(&'a self, meta: &Metadata<'_>) -> Self::Writer {
        GuiLogWriter {
            level: *meta.level(),
        }
    }
}
/// # Panics
/// In case tracing cannot be setup properly.
pub fn tracing_setup() -> WorkerGuard {
    let log_folder = get_log_folder(&DEFAULT_HOMEDIR);
    let file_appender = tracing_appender::rolling::daily(log_folder, "log");
    let (file_appender, guard_flush_file) = tracing_appender::non_blocking(file_appender);
    let file_appender = Layer::new()
        .with_writer(file_appender.with_max_level(Level::INFO))
        .with_line_number(true)
        .compact()
        .with_ansi(false)
        .with_file(true);
    #[cfg(not(feature = "print_debug"))]
    let stdout = Layer::new()
        .with_writer(io::stdout.with_max_level(Level::INFO))
        .with_file(true)
        .with_line_number(true);
    #[cfg(feature = "print_debug")]
    let stdout = Layer::new()
        .with_writer(io::stdout.with_max_level(Level::DEBUG))
        .with_file(true)
        .with_line_number(true);
    let gui_level = if cfg!(feature = "print_debug") {
        Level::DEBUG
    } else {
        Level::INFO
    };
    let gui_log = Layer::new()
        .with_writer(MakeGuiLogWriter.with_max_level(gui_level))
        .with_ansi(false)
        .compact();
    tracing_subscriber::registry()
        .with(file_appender)
        .with(stdout)
        .with(gui_log)
        .init();
    std::panic::set_hook(Box::new(|_| {
        let trace = Backtrace::new();
        BACKTRACE.with(move |b| b.borrow_mut().replace(trace));
    }));
    guard_flush_file
}

use std::sync::Once;
static INIT: Once = Once::new();

pub fn init_tracing_for_tests() {
    INIT.call_once(|| {
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_test_writer()
            .init();
    });
}

#[test]
fn test_gui_log_levels() {
    let subscriber = tracing_subscriber::registry()
        .with(Layer::new().with_writer(MakeGuiLogWriter).with_ansi(false));
    tracing::subscriber::with_default(subscriber, || {
        tracing::warn!("gui log test warning");
        tracing::error!("gui log test error");
    });
    with_gui_log(|lines| {
        let line_of = |msg: &str| lines.iter().find(|line| line.text.contains(msg));
        let warning = line_of("gui log test warning").unwrap();
        let error = line_of("gui log test error").unwrap();
        assert_eq!(warning.level, Level::WARN);
        assert_eq!(error.level, Level::ERROR);
    });
}
