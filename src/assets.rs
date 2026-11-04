//! Asset lookup across resource packs (zip or folder) and the client jar.
//! Earlier sources win, like Minecraft's resource pack stack.

use anyhow::{Context, Result};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

enum Source {
    Dir(PathBuf),
    Zip(Mutex<zip::ZipArchive<std::fs::File>>),
}

pub struct Assets {
    sources: Vec<(String, Source)>,
}

impl Assets {
    pub fn empty() -> Self {
        Assets { sources: Vec::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    pub fn describe(&self) -> Vec<String> {
        self.sources.iter().map(|(n, _)| n.clone()).collect()
    }

    /// Add a source at the lowest priority (call in order: packs first, jar last).
    pub fn push(&mut self, path: &Path) -> Result<()> {
        let src = if path.is_dir() {
            Source::Dir(path.to_path_buf())
        } else {
            let f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
            Source::Zip(Mutex::new(zip::ZipArchive::new(f).with_context(|| format!("reading zip {}", path.display()))?))
        };
        self.sources.push((path.display().to_string(), src));
        Ok(())
    }

    /// Read `assets/<ns>/<rel>`.
    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        for (_, s) in &self.sources {
            match s {
                Source::Dir(d) => {
                    if let Ok(b) = std::fs::read(d.join(path)) {
                        return Some(b);
                    }
                }
                Source::Zip(z) => {
                    let mut g = z.lock().unwrap();
                    let got = match g.by_name(path) {
                        Ok(mut f) => {
                            let mut b = Vec::with_capacity(f.size() as usize);
                            f.read_to_end(&mut b).ok().map(|_| b)
                        }
                        Err(_) => None,
                    };
                    if got.is_some() {
                        return got;
                    }
                }
            }
        }
        None
    }

    pub fn read_json(&self, path: &str) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.read(path)?).ok()
    }
}

/// "minecraft:block/stone" or "block/stone" -> ("minecraft", "block/stone")
pub fn split_id(id: &str) -> (&str, &str) {
    id.split_once(':').unwrap_or(("minecraft", id))
}
