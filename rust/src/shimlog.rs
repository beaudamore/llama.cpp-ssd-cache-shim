//! Tiny leveled logger shared by every module (stdout, one line per event).
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy)]
pub enum Level {
    Debug = 10,
    Info = 20,
    Warn = 30,
    #[allow(dead_code)]
    Error = 40,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

static LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);

pub fn set_level(name: &str) {
    let level = match name.to_ascii_lowercase().as_str() {
        "debug" => Level::Debug,
        "warn" => Level::Warn,
        "error" => Level::Error,
        _ => Level::Info,
    };
    LEVEL.store(level as u8, Ordering::Relaxed);
}

pub fn log(level: Level, msg: &str) {
    if level as u8 >= LEVEL.load(Ordering::Relaxed) {
        println!("{} shim {:5} {}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), level.name(), msg);
    }
}

/// `log!(Info, "slot {i} saved")`
macro_rules! log {
    ($level:ident, $($arg:tt)*) => {
        $crate::shimlog::log($crate::shimlog::Level::$level, &format!($($arg)*))
    };
}
