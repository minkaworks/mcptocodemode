use serde_json::{Map, Value, json};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy)]
pub struct BlobLimits {
    pub max_blob_bytes: u64,
    pub max_total_bytes: u64,
}

impl Default for BlobLimits {
    fn default() -> Self {
        BlobLimits { max_blob_bytes: 8 * 1024 * 1024, max_total_bytes: 32 * 1024 * 1024 }
    }
}

#[derive(Debug, Clone)]
pub struct StoredBlob {
    pub data: String,
    pub kind: String,
    pub mime_type: String,
}

/// Images, audio, and resource blobs from tool results, held for one session.
/// Code passes a handle to another tool and that tool receives the base64.
#[derive(Debug, Default)]
pub struct BlobStore {
    pub limits: BlobLimits,
    blobs: HashMap<String, StoredBlob>,
    total: u64,
}

impl BlobStore {
    pub fn new(limits: BlobLimits) -> Self {
        BlobStore { limits, blobs: HashMap::new(), total: 0 }
    }

    /// Keep base64 `data` and return its handle, or `None` when it does not fit.
    pub fn put(&mut self, data: &str, kind: &str, mime_type: &str) -> Option<Value> {
        let bytes = decoded_length(data);
        if bytes > self.limits.max_blob_bytes || self.total + bytes > self.limits.max_total_bytes {
            return None;
        }
        let id = format!("blob_{}", random_hex(8));
        self.blobs.insert(id.clone(), StoredBlob { data: data.to_string(), kind: kind.to_string(), mime_type: mime_type.to_string() });
        self.total += bytes;
        Some(json!({ "$handle": id, "type": kind, "mimeType": mime_type }))
    }

    pub fn get(&self, id: &str) -> Option<&StoredBlob> {
        self.blobs.get(id)
    }

    /// Decoded bytes held now.
    pub fn bytes(&self) -> u64 {
        self.total
    }

    pub fn len(&self) -> usize {
        self.blobs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.blobs.is_empty()
    }

    /// Replace every handle in a tool input with its base64. A handle is an
    /// object whose only keys are `$handle` and, optionally, `type` and
    /// `mimeType`. An unknown id fails the call.
    pub fn expand(&self, value: &Value) -> Result<Value, String> {
        match value {
            Value::Array(items) => Ok(Value::Array(items.iter().map(|item| self.expand(item)).collect::<Result<_, _>>()?)),
            Value::Object(record) => {
                if let Some(id) = handle_id(record) {
                    return match self.blobs.get(id) {
                        Some(stored) => Ok(Value::String(stored.data.clone())),
                        None => Err(format!("Unknown handle \"{id}\". Handles last until the session resets.")),
                    };
                }
                let mut out = Map::new();
                for (key, item) in record {
                    out.insert(key.clone(), self.expand(item)?);
                }
                Ok(Value::Object(out))
            }
            other => Ok(other.clone()),
        }
    }

    pub fn clear(&mut self) {
        self.blobs.clear();
        self.total = 0;
    }
}

fn handle_id(record: &Map<String, Value>) -> Option<&str> {
    let id = record.get("$handle")?.as_str()?;
    record.keys().all(|key| key == "$handle" || key == "type" || key == "mimeType").then_some(id)
}

fn decoded_length(base64: &str) -> u64 {
    let clean: String = base64.chars().filter(|c| !c.is_whitespace()).collect();
    let padding = if clean.ends_with("==") {
        2
    } else if clean.ends_with('=') {
        1
    } else {
        0
    };
    ((clean.len() as u64 * 3) / 4).saturating_sub(padding)
}

/// `bytes` random bytes as lowercase hex.
pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).expect("random bytes");
    hex(&buf)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
