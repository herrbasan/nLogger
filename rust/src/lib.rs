use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEFAULT_MAX_FILE_SIZE_BYTES: u64 = 10 * 1024 * 1024;
pub const DEFAULT_MAX_MAIN_LOG_FILES: usize = 10;
pub const DEFAULT_LOG_RETENTION_DAYS: u64 = 1;

const SECONDS_PER_DAY: u64 = 86_400;

// Kept in lockstep with src/logger.js so Rust and Node logs stay comparable:
// base64/binary blobs are replaced, and very long strings are truncated.
const BINARY_FIELDS: [&str; 7] = [
    "b64_json",
    "base64",
    "bytesBase64Encoded",
    "inlineData",
    "data",
    "buffer",
    "blob",
];
const BINARY_PLACEHOLDER: &str = "[BINARY_DATA]";
const LONG_STRING_THRESHOLD: usize = 500;
const TRUNCATE_TO_LENGTH: usize = 200;

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Level {
    Debug = 0,
    Info = 1,
    Warn = 2,
    Error = 3,
}

impl Level {
    pub fn parse(raw: &str) -> Result<Self, LoggerError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "debug" => Ok(Self::Debug),
            "info" => Ok(Self::Info),
            "warn" | "warning" => Ok(Self::Warn),
            "error" => Ok(Self::Error),
            other => Err(LoggerError::InvalidLevel(other.to_string())),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }

    pub const fn as_lower(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Debug,
            1 => Self::Info,
            2 => Self::Warn,
            _ => Self::Error,
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug)]
pub enum LoggerError {
    InvalidConfig(String),
    InvalidLevel(String),
    Io(std::io::Error),
}

impl fmt::Display for LoggerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid nlogger config: {msg}"),
            Self::InvalidLevel(val) => {
                write!(
                    f,
                    "unknown log level \"{val}\" (expected debug|info|warn|error)"
                )
            }
            Self::Io(err) => write!(f, "nlogger io error: {err}"),
        }
    }
}

impl std::error::Error for LoggerError {}

impl From<std::io::Error> for LoggerError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Str(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}
impl From<i32> for Value {
    fn from(v: i32) -> Self {
        Self::Int(v as i64)
    }
}
impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}
impl From<isize> for Value {
    fn from(v: isize) -> Self {
        Self::Int(v as i64)
    }
}
impl From<u16> for Value {
    fn from(v: u16) -> Self {
        Self::Uint(v as u64)
    }
}
impl From<u32> for Value {
    fn from(v: u32) -> Self {
        Self::Uint(v as u64)
    }
}
impl From<u64> for Value {
    fn from(v: u64) -> Self {
        Self::Uint(v)
    }
}
impl From<usize> for Value {
    fn from(v: usize) -> Self {
        Self::Uint(v as u64)
    }
}
impl From<f32> for Value {
    fn from(v: f32) -> Self {
        Self::Float(v as f64)
    }
}
impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}
impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Self::Str(v.to_string())
    }
}
impl From<String> for Value {
    fn from(v: String) -> Self {
        Self::Str(v)
    }
}
impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        match v {
            Some(inner) => inner.into(),
            None => Self::Null,
        }
    }
}
impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(v: Vec<T>) -> Self {
        Self::Array(v.into_iter().map(Into::into).collect())
    }
}

#[cfg(feature = "serde_json")]
impl From<&serde_json::Value> for Value {
    fn from(v: &serde_json::Value) -> Self {
        match v {
            serde_json::Value::Null => Self::Null,
            serde_json::Value::Bool(b) => Self::Bool(*b),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Self::Int(i)
                } else if let Some(u) = n.as_u64() {
                    Self::Uint(u)
                } else if let Some(f) = n.as_f64() {
                    Self::Float(f)
                } else {
                    Self::Null
                }
            }
            serde_json::Value::String(s) => Self::Str(s.clone()),
            serde_json::Value::Array(arr) => Self::Array(arr.iter().map(Self::from).collect()),
            serde_json::Value::Object(map) => Self::Object(
                map.iter()
                    .map(|(k, val)| (k.clone(), Self::from(val)))
                    .collect(),
            ),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Meta(Vec<(String, Value)>);

impl Meta {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    pub fn field(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.0.push((key.into(), value.into()));
        self
    }

    pub fn push(&mut self, key: impl Into<String>, value: impl Into<Value>) {
        self.0.push((key.into(), value.into()));
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[cfg(feature = "serde_json")]
    pub fn from_serde(value: &serde_json::Value) -> Option<Self> {
        match value {
            serde_json::Value::Null => None,
            serde_json::Value::Object(map) if map.is_empty() => None,
            serde_json::Value::Object(map) => Some(Self(
                map.iter()
                    .map(|(k, v)| (k.clone(), Value::from(v)))
                    .collect(),
            )),
            other => Some(Self(vec![("value".to_string(), Value::from(other))])),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub logs_dir: PathBuf,
    pub prefix: String,
    pub main_log_prefix: String,
    pub level: Level,
    pub max_file_size_bytes: u64,
    pub max_main_log_files: usize,
    pub retention_days: u64,
    pub enable_main_log: bool,
    pub stdout_echo: bool,
}

impl Config {
    pub fn new(prefix: impl Into<String>, logs_dir: impl Into<PathBuf>) -> Self {
        Self {
            logs_dir: logs_dir.into(),
            prefix: prefix.into(),
            main_log_prefix: "main".to_string(),
            level: Level::Info,
            max_file_size_bytes: DEFAULT_MAX_FILE_SIZE_BYTES,
            max_main_log_files: DEFAULT_MAX_MAIN_LOG_FILES,
            retention_days: DEFAULT_LOG_RETENTION_DAYS,
            enable_main_log: true,
            // On by default per infra_nlogger.md §6.3 so nPM captures stdout;
            // CLI/stdio-protocol callers opt out via `.with_stdout_echo(false)`.
            stdout_echo: true,
        }
    }

    pub fn with_env_overrides(mut self) -> Result<Self, LoggerError> {
        if let Ok(raw) = std::env::var("LOG_LEVEL") {
            if !raw.trim().is_empty() {
                self.level = Level::parse(&raw)?;
            }
        }
        if let Ok(raw) = std::env::var("LOG_RETENTION_DAYS") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let parsed: u64 = trimmed.parse().map_err(|_| {
                    LoggerError::InvalidConfig(format!(
                        "LOG_RETENTION_DAYS must be a non-negative integer, got \"{trimmed}\""
                    ))
                })?;
                self.retention_days = parsed;
            }
        }
        Ok(self)
    }

    pub fn with_level(mut self, level: Level) -> Self {
        self.level = level;
        self
    }

    pub fn with_max_file_size_bytes(mut self, bytes: u64) -> Self {
        self.max_file_size_bytes = bytes;
        self
    }

    pub fn with_max_main_log_files(mut self, count: usize) -> Self {
        self.max_main_log_files = count;
        self
    }

    pub fn with_retention_days(mut self, days: u64) -> Self {
        self.retention_days = days;
        self
    }

    pub fn with_stdout_echo(mut self, echo: bool) -> Self {
        self.stdout_echo = echo;
        self
    }

    pub fn with_main_log(mut self, enabled: bool) -> Self {
        self.enable_main_log = enabled;
        self
    }

    fn validate(&self) -> Result<(), LoggerError> {
        if self.prefix.is_empty()
            || !self
                .prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(LoggerError::InvalidConfig(format!(
                "prefix must be non-empty ASCII [A-Za-z0-9_-], got \"{}\"",
                self.prefix
            )));
        }
        if self.main_log_prefix.is_empty()
            || !self
                .main_log_prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(LoggerError::InvalidConfig(format!(
                "main_log_prefix must be non-empty ASCII [A-Za-z0-9_-], got \"{}\"",
                self.main_log_prefix
            )));
        }
        if self.max_file_size_bytes == 0 {
            return Err(LoggerError::InvalidConfig(
                "max_file_size_bytes must be > 0".to_string(),
            ));
        }
        if self.max_main_log_files == 0 {
            return Err(LoggerError::InvalidConfig(
                "max_main_log_files must be >= 1".to_string(),
            ));
        }
        // Reject at startup instead of overflowing the cutoff arithmetic later.
        if retention_cutoff(self.retention_days).is_none() {
            return Err(LoggerError::InvalidConfig(format!(
                "retention_days {} is too large (max {})",
                self.retention_days,
                u64::MAX / SECONDS_PER_DAY
            )));
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Logger {
    inner: Arc<Inner>,
}

struct Inner {
    logs_dir: PathBuf,
    main_log_prefix: String,
    session_id: String,
    session_file: PathBuf,
    max_file_size_bytes: u64,
    max_main_log_files: usize,
    enable_main_log: bool,
    stdout_echo: bool,
    min_level: AtomicU8,
    writer: Mutex<WriterState>,
}

struct WriterState {
    main_bytes: u64,
}

impl Logger {
    pub fn new(config: Config) -> Result<Self, LoggerError> {
        config.validate()?;
        fs::create_dir_all(&config.logs_dir)?;

        let session_id = format!("{}-{}", config.prefix, generate_short_id());
        let session_file = config.logs_dir.join(format!("{session_id}.log"));

        if config.retention_days > 0 {
            prune_session_logs(
                &config.logs_dir,
                &config.main_log_prefix,
                config.retention_days,
            );
        }

        // Create the session file eagerly: one file per session must exist even
        // when the process never emits a line above the level gate.
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&session_file)?;

        let mut main_bytes = 0u64;
        if config.enable_main_log {
            let main_zero = config
                .logs_dir
                .join(format!("{}-0.log", config.main_log_prefix));
            if let Ok(meta) = fs::metadata(&main_zero) {
                if meta.len() >= config.max_file_size_bytes {
                    rotate_main_logs(
                        &config.logs_dir,
                        &config.main_log_prefix,
                        config.max_main_log_files,
                    );
                } else {
                    main_bytes = meta.len();
                }
            }
            prune_main_logs(
                &config.logs_dir,
                &config.main_log_prefix,
                config.max_main_log_files,
            );
        }

        let inner = Arc::new(Inner {
            logs_dir: config.logs_dir,
            main_log_prefix: config.main_log_prefix,
            session_id,
            session_file,
            max_file_size_bytes: config.max_file_size_bytes,
            max_main_log_files: config.max_main_log_files,
            enable_main_log: config.enable_main_log,
            stdout_echo: config.stdout_echo,
            min_level: AtomicU8::new(config.level as u8),
            writer: Mutex::new(WriterState { main_bytes }),
        });

        Ok(Self { inner })
    }

    pub fn session_id(&self) -> &str {
        &self.inner.session_id
    }

    pub fn session_file(&self) -> &Path {
        &self.inner.session_file
    }

    pub fn main_log_file(&self) -> PathBuf {
        self.inner
            .logs_dir
            .join(format!("{}-0.log", self.inner.main_log_prefix))
    }

    pub fn logs_dir(&self) -> &Path {
        &self.inner.logs_dir
    }

    pub fn level(&self) -> Level {
        Level::from_u8(self.inner.min_level.load(Ordering::Relaxed))
    }

    pub fn set_level(&self, level: Level) {
        let prev = Level::from_u8(self.inner.min_level.swap(level as u8, Ordering::Relaxed));
        let ts = rfc3339_millis_now();
        let line = format!(
            "[{ts}] [INFO] [System] Log level changed: {} -> {}\n",
            prev.as_lower(),
            level.as_lower()
        );
        let _guard = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        append_line(&self.inner.session_file, line.as_bytes());
    }

    pub fn log(&self, level: Level, subsystem: &str, msg: &str, meta: Option<&Meta>) {
        if (level as u8) < self.inner.min_level.load(Ordering::Relaxed) {
            return;
        }

        let ts = rfc3339_millis_now();
        let clean_msg = sanitize_message(msg);
        let sanitized_meta = meta.filter(|m| !m.is_empty()).map(sanitize_meta);
        let non_empty_meta = sanitized_meta.as_ref();

        let mut meta_json = String::new();
        if let Some(m) = non_empty_meta {
            encode_meta(&mut meta_json, m);
        }

        let human_line = if meta_json.is_empty() {
            format!("[{ts}] [{}] [{subsystem}] {clean_msg}\n", level.as_str())
        } else {
            format!(
                "[{ts}] [{}] [{subsystem}] {clean_msg} {meta_json}\n",
                level.as_str()
            )
        };

        let json_line = if self.inner.enable_main_log {
            Some(build_jsonl_line(
                &ts,
                level,
                subsystem,
                &clean_msg,
                if meta_json.is_empty() {
                    None
                } else {
                    Some(meta_json.as_str())
                },
                &self.inner.session_id,
                self.inner.max_file_size_bytes,
            ))
        } else {
            None
        };

        let mut state = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());

        // Open-append-close per write so Windows directory entries reflect exact
        // file size immediately for nPM's statSync() and rotation never hits open-handle locks.
        append_line(&self.inner.session_file, human_line.as_bytes());

        if let Some(jline) = json_line {
            let main_path = self.main_log_file();
            let written_bytes = jline.len() as u64;
            append_line(&main_path, jline.as_bytes());
            state.main_bytes += written_bytes;
            if state.main_bytes >= self.inner.max_file_size_bytes {
                rotate_main_logs(
                    &self.inner.logs_dir,
                    &self.inner.main_log_prefix,
                    self.inner.max_main_log_files,
                );
                state.main_bytes = 0;
            }
        }

        if self.inner.stdout_echo {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(human_line.as_bytes());
        }
    }

    pub fn debug(&self, subsystem: &str, msg: &str) {
        self.log(Level::Debug, subsystem, msg, None);
    }

    pub fn debug_meta(&self, subsystem: &str, msg: &str, meta: Meta) {
        self.log(Level::Debug, subsystem, msg, Some(&meta));
    }

    pub fn info(&self, subsystem: &str, msg: &str) {
        self.log(Level::Info, subsystem, msg, None);
    }

    pub fn info_meta(&self, subsystem: &str, msg: &str, meta: Meta) {
        self.log(Level::Info, subsystem, msg, Some(&meta));
    }

    pub fn warn(&self, subsystem: &str, msg: &str) {
        self.log(Level::Warn, subsystem, msg, None);
    }

    pub fn warn_meta(&self, subsystem: &str, msg: &str, meta: Meta) {
        self.log(Level::Warn, subsystem, msg, Some(&meta));
    }

    pub fn error(&self, subsystem: &str, msg: &str) {
        self.log(Level::Error, subsystem, msg, None);
    }

    pub fn error_meta(&self, subsystem: &str, msg: &str, meta: Meta) {
        self.log(Level::Error, subsystem, msg, Some(&meta));
    }

    #[cfg(feature = "serde_json")]
    pub fn log_json(
        &self,
        level: Level,
        subsystem: &str,
        msg: &str,
        meta: Option<&serde_json::Value>,
    ) {
        let converted = meta.and_then(Meta::from_serde);
        self.log(level, subsystem, msg, converted.as_ref());
    }

    #[cfg(feature = "serde_json")]
    pub fn debug_json(&self, subsystem: &str, msg: &str, meta: Option<&serde_json::Value>) {
        self.log_json(Level::Debug, subsystem, msg, meta);
    }

    #[cfg(feature = "serde_json")]
    pub fn info_json(&self, subsystem: &str, msg: &str, meta: Option<&serde_json::Value>) {
        self.log_json(Level::Info, subsystem, msg, meta);
    }

    #[cfg(feature = "serde_json")]
    pub fn warn_json(&self, subsystem: &str, msg: &str, meta: Option<&serde_json::Value>) {
        self.log_json(Level::Warn, subsystem, msg, meta);
    }

    #[cfg(feature = "serde_json")]
    pub fn error_json(&self, subsystem: &str, msg: &str, meta: Option<&serde_json::Value>) {
        self.log_json(Level::Error, subsystem, msg, meta);
    }
}

fn append_line(path: &Path, bytes: &[u8]) {
    let result = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.flush()
        });
    if let Err(err) = result {
        let _ = writeln!(
            std::io::stderr(),
            "[nlogger] write failed for {}: {err}",
            path.display()
        );
    }
}

fn rotate_main_logs(dir: &Path, main_prefix: &str, max_files: usize) {
    if max_files <= 1 {
        let current = dir.join(format!("{main_prefix}-0.log"));
        if current.exists() {
            if let Err(err) = fs::remove_file(&current) {
                let _ = writeln!(
                    std::io::stderr(),
                    "[nlogger] main log reset failed for {}: {err}",
                    current.display()
                );
            }
        }
        return;
    }

    let max_rotated = max_files - 1;
    let prefix_dash = format!("{main_prefix}-");

    let mut indices: Vec<usize> = Vec::new();
    match fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(s) = name.to_str() else { continue };
                if let Some(idx) = parse_main_index(s, &prefix_dash) {
                    if idx > 0 {
                        indices.push(idx);
                    }
                }
            }
        }
        Err(err) => {
            let _ = writeln!(
                std::io::stderr(),
                "[nlogger] rotation scan failed in {}: {err}",
                dir.display()
            );
            return;
        }
    }

    indices.sort_unstable_by(|a, b| b.cmp(a));

    for idx in indices {
        let old_path = dir.join(format!("{main_prefix}-{idx}.log"));
        if idx >= max_rotated {
            if let Err(err) = fs::remove_file(&old_path) {
                let _ = writeln!(
                    std::io::stderr(),
                    "[nlogger] failed removing oldest rotated log {}: {err}",
                    old_path.display()
                );
            }
        } else {
            let new_path = dir.join(format!("{main_prefix}-{}.log", idx + 1));
            rename_replace(&old_path, &new_path);
        }
    }

    let current = dir.join(format!("{main_prefix}-0.log"));
    if current.exists() {
        let first_rotated = dir.join(format!("{main_prefix}-1.log"));
        rename_replace(&current, &first_rotated);
    }
}

fn rename_replace(from: &Path, to: &Path) {
    if to.exists() {
        if let Err(err) = fs::remove_file(to) {
            let _ = writeln!(
                std::io::stderr(),
                "[nlogger] failed removing rotation target {}: {err}",
                to.display()
            );
        }
    }
    if let Err(err) = fs::rename(from, to) {
        let _ = writeln!(
            std::io::stderr(),
            "[nlogger] failed rotating {} -> {}: {err}",
            from.display(),
            to.display()
        );
    }
}

fn prune_main_logs(dir: &Path, main_prefix: &str, max_files: usize) {
    let keep_max = max_files.saturating_sub(1);
    let prefix_dash = format!("{main_prefix}-");
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if let Some(idx) = parse_main_index(s, &prefix_dash) {
            if idx > keep_max {
                if let Err(err) = fs::remove_file(entry.path()) {
                    let _ = writeln!(
                        std::io::stderr(),
                        "[nlogger] failed pruning excess main log {}: {err}",
                        entry.path().display()
                    );
                }
            }
        }
    }
}

fn retention_cutoff(retention_days: u64) -> Option<SystemTime> {
    let secs = retention_days.checked_mul(SECONDS_PER_DAY)?;
    SystemTime::now().checked_sub(Duration::from_secs(secs))
}

fn prune_session_logs(dir: &Path, main_prefix: &str, retention_days: u64) {
    let Some(cutoff) = retention_cutoff(retention_days) else {
        return;
    };
    let main_prefix_dash = format!("{main_prefix}-");
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if !s.ends_with(".log") || s.starts_with(&main_prefix_dash) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if modified < cutoff {
            if let Err(err) = fs::remove_file(entry.path()) {
                let _ = writeln!(
                    std::io::stderr(),
                    "[nlogger] failed pruning old session log {}: {err}",
                    entry.path().display()
                );
            }
        }
    }
}

fn parse_main_index(filename: &str, prefix_dash: &str) -> Option<usize> {
    let rest = filename.strip_prefix(prefix_dash)?;
    let digits = rest.strip_suffix(".log")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn sanitize_meta(meta: &Meta) -> Meta {
    if !meta.0.iter().any(|(_, v)| needs_sanitize(v)) {
        return meta.clone();
    }
    Meta(
        meta.0
            .iter()
            .map(|(k, v)| (k.clone(), sanitize_value(v)))
            .collect(),
    )
}

fn needs_sanitize(value: &Value) -> bool {
    match value {
        // Byte length is a superset gate for char length: >=100 bytes is implied
        // by >100 chars, and a false positive only costs a no-op deep copy.
        Value::Str(s) => s.len() > 100,
        Value::Array(_) | Value::Object(_) => true,
        _ => false,
    }
}

fn sanitize_value(value: &Value) -> Value {
    match value {
        Value::Str(s) => sanitize_string(s),
        Value::Array(items) => Value::Array(items.iter().map(sanitize_value).collect()),
        Value::Object(entries) => Value::Object(
            entries
                .iter()
                .map(|(k, v)| {
                    if BINARY_FIELDS.contains(&k.as_str()) {
                        if let Value::Str(s) = v {
                            if s.len() > 100 {
                                return (k.clone(), binary_placeholder(s));
                            }
                        }
                    }
                    (k.clone(), sanitize_value(v))
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn sanitize_string(s: &str) -> Value {
    let char_len = s.chars().count();
    if char_len <= LONG_STRING_THRESHOLD {
        return Value::Str(s.to_string());
    }
    if is_base64_payload(s) {
        return binary_placeholder(s);
    }
    let head: String = s.chars().take(TRUNCATE_TO_LENGTH).collect();
    Value::Str(format!("{head}... [{char_len} chars total]"))
}

fn binary_placeholder(s: &str) -> Value {
    Value::Str(format!("{BINARY_PLACEHOLDER}({} chars)", s.chars().count()))
}

fn is_base64_payload(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
}

fn sanitize_message(message: &str) -> String {
    let mut expanded = String::with_capacity(message.len());
    let mut chars = message.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                expanded.push_str("\\n");
            }
            '\n' => expanded.push_str("\\n"),
            '\t' => expanded.push_str("    "),
            other => expanded.push(other),
        }
    }

    let mut collapsed = String::with_capacity(expanded.len());
    let mut prev_space = false;
    for c in expanded.chars() {
        if c == ' ' {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(c);
            prev_space = false;
        }
    }
    collapsed.trim().to_string()
}

fn build_jsonl_line(
    ts: &str,
    level: Level,
    subsystem: &str,
    msg: &str,
    meta_json: Option<&str>,
    session: &str,
    max_bytes: u64,
) -> String {
    let line = serialize_entry(ts, level, subsystem, msg, meta_json, session);
    if line.len() as u64 <= max_bytes {
        return line;
    }

    // Re-serialize with truncated msg (and dropped meta if still over limit)
    // so oversized lines remain valid JSONL instead of splitting mid-object.
    let suffix = "… [TRUNCATED]";
    let keep = msg.len().min(1000);
    let mut truncated_msg = truncate_utf8(msg, keep).to_string();
    truncated_msg.push_str(suffix);

    let retry = serialize_entry(ts, level, subsystem, &truncated_msg, meta_json, session);
    if retry.len() as u64 <= max_bytes {
        return retry;
    }

    let meta_dropped = serialize_entry(
        ts,
        level,
        subsystem,
        &truncated_msg,
        Some("{\"_truncated\":true}"),
        session,
    );
    if meta_dropped.len() as u64 <= max_bytes {
        return meta_dropped;
    }

    let overhead = serialize_entry(ts, level, subsystem, suffix, None, session).len() as u64;
    let mut budget = max_bytes.saturating_sub(overhead) as usize;
    loop {
        let mut tight = truncate_utf8(msg, budget).to_string();
        tight.push_str(suffix);
        let candidate = serialize_entry(ts, level, subsystem, &tight, None, session);
        if candidate.len() as u64 <= max_bytes || budget == 0 {
            return candidate;
        }
        budget = budget
            .saturating_sub(((candidate.len() as u64).saturating_sub(max_bytes) as usize).max(1));
    }
}

fn serialize_entry(
    ts: &str,
    level: Level,
    subsystem: &str,
    msg: &str,
    meta_json: Option<&str>,
    session: &str,
) -> String {
    let mut out = String::with_capacity(128 + msg.len() + meta_json.map_or(0, str::len));
    out.push_str("{\"ts\":");
    encode_str(&mut out, ts);
    out.push_str(",\"level\":");
    encode_str(&mut out, level.as_str());
    out.push_str(",\"type\":");
    encode_str(&mut out, subsystem);
    out.push_str(",\"msg\":");
    encode_str(&mut out, msg);
    if let Some(meta) = meta_json {
        out.push_str(",\"meta\":");
        out.push_str(meta);
    }
    out.push_str(",\"session\":");
    encode_str(&mut out, session);
    out.push_str("}\n");
    out
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn encode_meta(out: &mut String, meta: &Meta) {
    out.push('{');
    for (i, (k, v)) in meta.0.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        encode_str(out, k);
        out.push(':');
        encode_value(out, v);
    }
    out.push('}');
}

fn encode_value(out: &mut String, val: &Value) {
    match val {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Int(i) => {
            use std::fmt::Write;
            let _ = write!(out, "{i}");
        }
        Value::Uint(u) => {
            use std::fmt::Write;
            let _ = write!(out, "{u}");
        }
        Value::Float(f) => {
            if f.is_finite() {
                use std::fmt::Write;
                let _ = write!(out, "{f}");
            } else {
                out.push_str("null");
            }
        }
        Value::Str(s) => encode_str(out, s),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                encode_value(out, item);
            }
            out.push(']');
        }
        Value::Object(entries) => {
            out.push('{');
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                encode_str(out, k);
                out.push(':');
                encode_value(out, v);
            }
            out.push('}');
        }
    }
}

fn encode_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn generate_short_id() -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
    let seq = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id() as u64;
    let mut x = nanos.wrapping_add(seq.wrapping_mul(0x9E37_79B9_7F4A_7C15)) ^ pid.rotate_left(17);
    // SplitMix64 finalizer for uniform base-36 distribution across rapid invocations.
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;

    let mut out = String::with_capacity(6);
    for _ in 0..6 {
        out.push(ALPHABET[(x % 36) as usize] as char);
        x /= 36;
    }
    out
}

pub fn rfc3339_millis_now() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    format_rfc3339_millis(dur.as_secs(), dur.subsec_millis())
}

pub fn format_rfc3339_millis(unix_secs: u64, millis: u32) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

// Howard Hinnant's civil_from_days algorithm (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nlogger_test_{name}_{}_{}",
            std::process::id(),
            SESSION_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rfc3339_dates_exact() {
        assert_eq!(format_rfc3339_millis(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            format_rfc3339_millis(951_782_400, 42),
            "2000-02-29T00:00:00.042Z"
        );
        assert_eq!(
            format_rfc3339_millis(1_774_190_006, 713),
            "2026-03-22T14:33:26.713Z"
        );
        assert_eq!(
            format_rfc3339_millis(4_107_542_400, 999),
            "2100-03-01T00:00:00.999Z"
        );
    }

    #[test]
    fn invalid_config_fails_loud() {
        let dir = temp_dir("invalid_cfg");
        assert!(Logger::new(Config::new("", &dir)).is_err());
        assert!(Logger::new(Config::new("bad/prefix", &dir)).is_err());
        assert!(Logger::new(Config::new("ndb", &dir).with_max_file_size_bytes(0)).is_err());
        assert!(Logger::new(Config::new("ndb", &dir).with_max_main_log_files(0)).is_err());
        assert!(Level::parse("verbose").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn level_gating_and_runtime_change() {
        let dir = temp_dir("levels");
        let logger = Logger::new(
            Config::new("ndb", &dir)
                .with_level(Level::Warn)
                .with_stdout_echo(false),
        )
        .unwrap();

        logger.debug("Sys", "d1");
        logger.info("Sys", "i1");
        logger.warn("Sys", "w1");
        logger.error("Sys", "e1");

        logger.set_level(Level::Debug);
        logger.debug("Sys", "d2");

        let main = fs::read_to_string(logger.main_log_file()).unwrap();
        let lines: Vec<&str> = main.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("\"level\":\"WARN\"") && lines[0].contains("\"msg\":\"w1\""));
        assert!(lines[1].contains("\"level\":\"ERROR\"") && lines[1].contains("\"msg\":\"e1\""));
        assert!(lines[2].contains("\"level\":\"DEBUG\"") && lines[2].contains("\"msg\":\"d2\""));

        let session = fs::read_to_string(logger.session_file()).unwrap();
        assert!(session.contains("Log level changed: warn -> debug"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn omits_empty_meta_and_escapes_json() {
        let dir = temp_dir("escaping");
        let logger = Logger::new(Config::new("ndb", &dir).with_stdout_echo(false)).unwrap();

        logger.info("Http", "line1\nline2\t\"quoted\"\\path");
        logger.info_meta(
            "Http",
            "with meta",
            Meta::new()
                .field("port", 8323u16)
                .field("ok", true)
                .field("note", "a\"b\\c\x01")
                .field("nan", f64::NAN),
        );
        logger.info_meta("Http", "empty meta", Meta::new());

        let main = fs::read_to_string(logger.main_log_file()).unwrap();
        let lines: Vec<&str> = main.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(!lines[0].contains("\"meta\""));
        assert!(lines[0].contains("line1\\\\nline2 \\\"quoted\\\"\\\\path"));
        assert!(lines[1].contains(
            "\"meta\":{\"port\":8323,\"ok\":true,\"note\":\"a\\\"b\\\\c\\u0001\",\"nan\":null}"
        ));
        assert!(!lines[2].contains("\"meta\""));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rolling_ring_buffer_order_and_cap() {
        let dir = temp_dir("rolling");
        let logger = Logger::new(
            Config::new("ndb", &dir)
                .with_max_file_size_bytes(160)
                .with_max_main_log_files(3)
                .with_stdout_echo(false),
        )
        .unwrap();

        for i in 0..8 {
            logger.info("Roll", &format!("entry-{i:02}-{}", "x".repeat(60)));
        }

        assert!(dir.join("main-1.log").exists());
        assert!(dir.join("main-2.log").exists());
        assert!(!dir.join("main-3.log").exists());

        let m1 = fs::read_to_string(dir.join("main-1.log")).unwrap();
        let m2 = fs::read_to_string(dir.join("main-2.log")).unwrap();
        let idx1: usize = m1.split("entry-").nth(1).unwrap()[..2].parse().unwrap();
        let idx2: usize = m2.split("entry-").nth(1).unwrap()[..2].parse().unwrap();
        assert!(
            idx1 > idx2,
            "main-1 ({idx1}) must be newer than main-2 ({idx2})"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_line_is_truncated_as_valid_jsonl() {
        let dir = temp_dir("oversized");
        let logger = Logger::new(
            Config::new("ndb", &dir)
                .with_max_file_size_bytes(300)
                .with_max_main_log_files(3)
                .with_stdout_echo(false),
        )
        .unwrap();

        let huge = "ä".repeat(500);
        logger.warn_meta("Big", &huge, Meta::new().field("blob", "z".repeat(400)));

        let path = if dir.join("main-1.log").exists() {
            dir.join("main-1.log")
        } else {
            dir.join("main-0.log")
        };
        let content = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("… [TRUNCATED]"));
        assert!(lines[0].starts_with("{\"ts\":") && lines[0].ends_with('}'));
        assert!(content.len() <= 300);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_writers_never_corrupt_jsonl() {
        let dir = temp_dir("concurrent");
        let logger = Logger::new(Config::new("ndb", &dir).with_stdout_echo(false)).unwrap();

        let mut handles = Vec::new();
        for t in 0..8 {
            let l = logger.clone();
            handles.push(thread::spawn(move || {
                for i in 0..40 {
                    l.info_meta(
                        "Worker",
                        &format!("t{t}-m{i}"),
                        Meta::new().field("t", t).field("i", i),
                    );
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let main = fs::read_to_string(logger.main_log_file()).unwrap();
        let lines: Vec<&str> = main.lines().collect();
        assert_eq!(lines.len(), 320);
        for line in lines {
            assert!(line.starts_with("{\"ts\":") && line.ends_with('}'));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn retention_prunes_old_session_logs_only() {
        let dir = temp_dir("retention");

        let old_session = dir.join("old-abc123.log");
        let fresh_session = dir.join("fresh-abc123.log");
        let old_main = dir.join("main-1.log");
        for path in [&old_session, &fresh_session, &old_main] {
            fs::write(path, "{}\n").unwrap();
        }

        let three_days_ago = SystemTime::now() - Duration::from_secs(3 * SECONDS_PER_DAY);
        for path in [&old_session, &old_main] {
            let file = OpenOptions::new().write(true).open(path).unwrap();
            file.set_times(fs::FileTimes::new().set_modified(three_days_ago))
                .unwrap();
        }

        let logger = Logger::new(Config::new("ndb", &dir).with_retention_days(1)).unwrap();

        assert!(!old_session.exists(), "stale session log must be pruned");
        assert!(fresh_session.exists(), "fresh session log must survive");
        assert!(
            old_main.exists(),
            "main-*.log is count-managed and must never be age-pruned"
        );
        assert!(
            logger.session_file().exists(),
            "session file must exist before the first log line"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn retention_days_overflow_fails_loud() {
        assert!(retention_cutoff(u64::MAX).is_none());
        assert!(retention_cutoff(DEFAULT_LOG_RETENTION_DAYS).is_some());
        let dir = temp_dir("retention_overflow");
        match Logger::new(Config::new("ndb", &dir).with_retention_days(u64::MAX)) {
            Err(LoggerError::InvalidConfig(_)) => {}
            Err(other) => panic!("unexpected error kind: {other}"),
            Ok(_) => panic!("oversized retention_days must be rejected at construction"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn binary_and_oversized_meta_are_sanitized() {
        let dir = temp_dir("sanitize_meta");
        let logger = Logger::new(Config::new("ndb", &dir)).unwrap();

        let blob = "A".repeat(600);
        let prose = "b ".repeat(350);
        logger.info_meta(
            "Store",
            "payload",
            Meta::new()
                .field("base64", blob.clone())
                .field("payload", blob.clone())
                .field("note", prose.clone())
                .field("nested", Value::Array(vec![Value::from(prose.clone())])),
        );

        let main = fs::read_to_string(logger.main_log_file()).unwrap();
        assert!(main.contains("\"base64\":\"[BINARY_DATA](600 chars)\""));
        assert!(main.contains("\"payload\":\"[BINARY_DATA](600 chars)\""));
        assert!(main.contains("... [700 chars total]"));
        assert!(
            !main.contains(&"A".repeat(50)),
            "raw base64 must not reach the log"
        );
        assert!(
            !main.contains(&"b ".repeat(150)),
            "raw long string must not reach the log"
        );

        let session = fs::read_to_string(logger.session_file()).unwrap();
        assert!(session.contains("[BINARY_DATA](600 chars)"));
        assert!(!session.contains(&"A".repeat(50)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "serde_json")]
    #[test]
    fn serde_json_meta_bridge() {
        let dir = temp_dir("serde");
        let logger = Logger::new(Config::new("ndb", &dir).with_stdout_echo(false)).unwrap();
        let val = serde_json::json!({"db": "memories", "count": 42});
        logger.info_json("Store", "loaded", Some(&val));
        logger.info_json("Store", "empty", Some(&serde_json::json!({})));

        let main = fs::read_to_string(logger.main_log_file()).unwrap();
        let lines: Vec<&str> = main.lines().collect();
        assert_eq!(lines.len(), 2);
        let parsed: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(parsed["meta"]["db"], "memories");
        assert_eq!(parsed["meta"]["count"], 42);
        let parsed2: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert!(parsed2.get("meta").is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
