//! `localStorage` of a web wallpaper, kept by the host in one JSON file per folder.
//!
//! Two WebKit processes sharing a data directory lose each other's `localStorage` writes (the
//! `SQLite` database stays locked by one of them), which happens during every worker hand-off and
//! with one worker per monitor. So [`PRELOAD_JS`] replaces `window.localStorage`: it reads the
//! file through the asset server and sends changes over IPC, and [`Store::apply`] merges them key
//! by key under an `flock`.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use serde_json::Value;

/// Path under which the asset server answers with the stored items.
pub(super) const URL_PATH: &str = "/__frame_storage";

/// Most characters of keys and values one wallpaper may keep, as browsers allow about 5 MiB.
const QUOTA: usize = 5 * 1024 * 1024;

/// Most keys one wallpaper may keep.
const MAX_KEYS: usize = 10_000;

/// Runs before the page: a `Storage` look-alike over the host's file. If the file cannot be
/// fetched, the page keeps WebKit's own `localStorage`.
pub(super) const PRELOAD_JS: &str = r#"
(function() {
  if (window.__frameStorage || !window.ipc) return;
  var data;
  try {
    var request = new XMLHttpRequest();
    request.open("GET", "/__frame_storage", false);
    request.send();
    if (request.status !== 200) return;
    data = new Map(Object.entries(JSON.parse(request.responseText)));
  } catch (e) { console.error("frame-rust: localStorage is not shared", e); return; }
  var used = 0;
  data.forEach(function(v, k) { used += k.length + v.length; });
  var queue = [];
  var post = window.ipc.postMessage.bind(window.ipc);
  function send() {
    var ops = queue;
    queue = [];
    post(JSON.stringify({ type: "frameStorage", ops: ops }));
  }
  function push(op) {
    if (!queue.length) queueMicrotask(send);
    queue.push(op);
  }
  var api = {
    getItem: function(k) { k = String(k); return data.has(k) ? data.get(k) : null; },
    setItem: function(k, v) {
      k = String(k);
      v = String(v);
      var next = used + k.length + v.length - (data.has(k) ? k.length + data.get(k).length : 0);
      if (next > 5242880 || (!data.has(k) && data.size >= 10000)) throw new DOMException("localStorage is full", "QuotaExceededError");
      used = next;
      data.set(k, v);
      push([k, v]);
    },
    removeItem: function(k) {
      k = String(k);
      if (!data.has(k)) return;
      used -= k.length + data.get(k).length;
      data.delete(k);
      push([k, null]);
    },
    clear: function() { data.clear(); used = 0; push([]); },
    key: function(i) { return Array.from(data.keys())[i >>> 0] ?? null; }
  };
  var proxy = new Proxy(Object.create(Storage.prototype), {
    get: function(target, p) {
      if (p === "length") return data.size;
      if (Object.prototype.hasOwnProperty.call(api, p)) return api[p];
      if (data.has(p)) return data.get(p);
      return Reflect.get(target, p);
    },
    set: function(target, p, v) {
      if (typeof p === "symbol") return Reflect.set(target, p, v);
      api.setItem(p, v);
      return true;
    },
    has: function(target, p) { return data.has(p) || p in target; },
    deleteProperty: function(target, p) { api.removeItem(p); return true; },
    ownKeys: function() { return Array.from(data.keys()); },
    getOwnPropertyDescriptor: function(target, p) {
      if (!data.has(p)) return undefined;
      return { value: data.get(p), writable: true, enumerable: true, configurable: true };
    }
  });
  Object.defineProperty(window, "localStorage", { configurable: true, get: function() { return proxy; } });
  window.__frameStorage = true;
})();
"#;

/// The stored items of one wallpaper.
#[derive(Debug, Clone)]
pub(super) struct Store {
    /// The wallpaper's data directory.
    dir: PathBuf,
}

impl Store {
    pub(super) const fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Returns the items as a JSON object.
    pub(super) fn json(&self) -> String {
        match self.read() {
            Ok(items) => serde_json::to_string(&items).unwrap_or_else(|_| "{}".to_string()),
            Err(err) => {
                tracing::warn!(error = %err, "cannot read the wallpaper's localStorage");
                "{}".to_string()
            }
        }
    }

    fn read(&self) -> io::Result<BTreeMap<String, String>> {
        match fs::read(self.dir.join("storage.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(err) => Err(err),
        }
    }

    /// Applies the operations of one IPC message: `[key, value]` sets, `[key, null]` removes and
    /// `[]` clears. Does nothing to a file it cannot read, so that no data is overwritten.
    pub(super) fn apply(&self, ops: &[Value]) -> io::Result<()> {
        let lock: File = private_file(&self.dir.join("storage.lock"))?;
        lock.lock()?;
        let mut items = self.read()?;
        for op in ops.iter().filter_map(Value::as_array) {
            match (op.first().and_then(Value::as_str), op.get(1)) {
                (Some(key), Some(Value::String(value))) => {
                    items.insert(key.to_string(), value.clone());
                }
                (Some(key), _) => {
                    items.remove(key);
                }
                (None, _) => items.clear(),
            }
        }
        // Counted in UTF-16 units, as the page does.
        let size: usize = items
            .iter()
            .map(|(k, v)| k.encode_utf16().count() + v.encode_utf16().count())
            .sum();
        if size > QUOTA || items.len() > MAX_KEYS {
            return Err(io::Error::other("localStorage quota exceeded"));
        }
        // Readers take no lock: they see the old file or the new one.
        let next = self.dir.join("storage.json.new");
        private_file(&next)?.write_all(&serde_json::to_vec(&items).map_err(io::Error::other)?)?;
        fs::rename(next, self.dir.join("storage.json"))
    }
}

/// Opens `path` empty for writing, readable by this user only.
fn private_file(path: &std::path::Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn writers_merge_key_by_key_and_an_unreadable_file_is_kept() {
        let dir = std::env::temp_dir().join(format!("frame_web_store_{}", std::process::id()));
        fs::create_dir_all(&dir).expect("dir");
        std::thread::scope(|scope| {
            for writer in ["a", "b"] {
                let store = Store::new(dir.clone());
                scope.spawn(move || {
                    for i in 0..100 {
                        let op = json!([format!("{writer}{i}"), "v"]);
                        store.apply(&[op]).expect("apply");
                    }
                });
            }
        });
        let store = Store::new(dir.clone());
        assert_eq!(store.read().expect("read").len(), 200);
        store
            .apply(&[json!(["a0", null]), json!(["b0", "new"])])
            .expect("apply");
        assert_eq!(store.read().expect("read").len(), 199);
        assert_eq!(store.read().expect("read")["b0"], "new");
        store.apply(&[json!([])]).expect("clear");
        assert_eq!(store.json(), "{}");

        let many: Vec<_> = (0..=MAX_KEYS).map(|i| json!([i.to_string(), ""])).collect();
        assert!(store.apply(&many).is_err(), "too many keys");
        assert!(
            store.apply(&[json!(["k", "x".repeat(QUOTA)])]).is_err(),
            "too large"
        );
        assert_eq!(store.json(), "{}");

        fs::write(dir.join("storage.json"), "not json").expect("damage");
        assert!(store.apply(&[json!(["k", "v"])]).is_err());
        assert_eq!(
            fs::read_to_string(dir.join("storage.json")).expect("kept"),
            "not json"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
