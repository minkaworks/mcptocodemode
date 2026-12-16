use crate::collate::locale_compare;
use crate::config::{Env, ServerSpec};
use crate::types::ListedTool;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Bump when the stored shape changes. Old entries are then ignored.
const FORMAT: u64 = 3;

/// Tool lists from earlier connects, one entry per server spec. A server with
/// an entry can be searched and described without launching it.
pub trait CatalogCache: Send + Sync {
    fn read(&self, spec: &ServerSpec) -> Option<Vec<ListedTool>>;
    fn write(&self, spec: &ServerSpec, tools: &[ListedTool]);
    /// True when this spec turned out to launch mcptocodemode itself.
    fn is_self(&self, spec: &ServerSpec) -> bool;
    fn mark_self(&self, spec: &ServerSpec);
}

fn sorted(record: &Option<Vec<(String, String)>>) -> Value {
    let mut entries = record.clone().unwrap_or_default();
    entries.sort_by(|a, b| locale_compare(&a.0, &b.0));
    Value::Array(entries.into_iter().map(|(k, v)| json!([k, v])).collect())
}

/// Key for one spec. Everything that changes what the server could answer is
/// hashed, headers and env included. Only the hash is written.
pub fn spec_key(spec: &ServerSpec) -> String {
    let identity = json!({
        "format": FORMAT,
        "name": spec.name,
        "transport": spec.transport.as_str(),
        "command": spec.command,
        "args": spec.args.clone().unwrap_or_default(),
        "env": sorted(&spec.env),
        "cwd": spec.cwd,
        "url": spec.url,
        "headers": sorted(&spec.headers),
    });
    let digest = Sha256::digest(identity.to_string().as_bytes());
    crate::blobs::hex(&digest)[..32].to_string()
}

/// `CODEMODE_CACHE_DIR`, else `$XDG_CACHE_HOME/mcptocodemode`, else `~/.cache/mcptocodemode`.
pub fn default_cache_dir(env: &Env, home: &Path) -> PathBuf {
    if let Some(dir) = env.get("CODEMODE_CACHE_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    match env.get("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("mcptocodemode"),
        None => home.join(".cache").join("mcptocodemode"),
    }
}

/// A cache in a directory. A missing or unreadable entry is a miss, and a failed write is ignored.
pub struct FileCache {
    dir: PathBuf,
}

impl FileCache {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        FileCache { dir: dir.into() }
    }

    fn file(&self, spec: &ServerSpec) -> PathBuf {
        self.dir.join(format!("{}.json", spec_key(spec)))
    }

    fn load(&self, spec: &ServerSpec) -> Option<Value> {
        let text = std::fs::read_to_string(self.file(spec)).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn store(&self, spec: &ServerSpec, body: Value) {
        let mut record = json!({ "format": FORMAT, "server": spec.name, "savedAt": iso_now() });
        if let (Some(target), Some(extra)) = (record.as_object_mut(), body.as_object()) {
            for (k, v) in extra {
                target.insert(k.clone(), v.clone());
            }
        }
        let _ = write_private(&self.dir, &self.file(spec), &format!("{}\n", record));
    }
}

impl CatalogCache for FileCache {
    fn read(&self, spec: &ServerSpec) -> Option<Vec<ListedTool>> {
        let stored = self.load(spec)?;
        if stored.get("format").and_then(Value::as_u64) != Some(FORMAT) {
            return None;
        }
        let tools = stored.get("tools")?.as_array()?;
        let parsed: Vec<ListedTool> = tools
            .iter()
            .filter(|tool| tool.is_object() && tool.get("name").is_some_and(Value::is_string))
            .filter_map(|tool| serde_json::from_value(tool.clone()).ok())
            .collect();
        (parsed.len() == tools.len()).then_some(parsed)
    }

    fn write(&self, spec: &ServerSpec, tools: &[ListedTool]) {
        self.store(spec, json!({ "tools": tools }));
    }

    fn is_self(&self, spec: &ServerSpec) -> bool {
        self.load(spec)
            .is_some_and(|s| s.get("format").and_then(Value::as_u64) == Some(FORMAT) && s.get("self") == Some(&Value::Bool(true)))
    }

    fn mark_self(&self, spec: &ServerSpec) {
        self.store(spec, json!({ "self": true }));
    }
}

/// Write a file only the user can read, through a temporary file and a rename.
pub fn write_private(dir: &Path, target: &Path, text: &str) -> std::io::Result<()> {
    create_private_dir(dir)?;
    let temp = target.with_extension(format!("{}.tmp", std::process::id()));
    write_with_mode(&temp, text, 0o600)?;
    std::fs::rename(&temp, target)
}

pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

pub fn write_with_mode(path: &Path, text: &str, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(path)?;
        file.write_all(text.as_bytes())
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        std::fs::write(path, text)
    }
}

/// Now as `new Date().toISOString()`.
pub fn iso_now() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    iso_from_millis(now.as_millis() as i64)
}

pub fn iso_from_millis(millis: i64) -> String {
    let secs = millis.div_euclid(1000);
    let ms = millis.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{d:02}T{h:02}:{m:02}:{s:02}.{ms:03}Z")
}
