//! Memory files on disk: the source of truth. Shared memories live in
//! `.hippocampus/memories/`, private ones in `.hippocampus/.local/private/`.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use crate::model::{Memory, Visibility};

/// A memory file that could not be parsed. Reported, never fatal.
#[derive(Debug, Clone)]
pub struct LoadError {
    pub path: PathBuf,
    pub error: String,
}

#[derive(Debug, Clone)]
pub struct Loaded {
    pub memory: Memory,
    pub path: PathBuf,
}

pub struct Store {
    pub shared_dir: PathBuf,
    pub private_dir: PathBuf,
}

impl Store {
    pub fn new(shared_dir: PathBuf, private_dir: PathBuf) -> Self {
        Self {
            shared_dir,
            private_dir,
        }
    }

    fn dir_for(&self, v: Visibility) -> &Path {
        match v {
            Visibility::Shared => &self.shared_dir,
            Visibility::Private => &self.private_dir,
        }
    }

    /// All memory file paths, sorted (ULID prefix = creation order).
    pub fn paths(&self) -> Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for dir in [&self.shared_dir, &self.private_dir] {
            if !dir.exists() {
                continue;
            }
            for entry in fs::read_dir(dir)? {
                let p = entry?.path();
                if p.is_file() && p.extension().is_some_and(|e| e == "md") {
                    out.push(p);
                }
            }
        }
        out.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
        Ok(out)
    }

    /// Load every memory. Malformed files are returned as errors, not raised,
    /// so one bad file never takes the server down.
    pub fn load_all(&self) -> Result<(Vec<Loaded>, Vec<LoadError>)> {
        let mut ok = Vec::new();
        let mut bad = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for path in self.paths()? {
            match fs::read_to_string(&path)
                .map_err(anyhow::Error::from)
                .and_then(|t| Memory::parse_file(&t))
            {
                Ok(memory) => {
                    if !seen.insert(memory.meta.id.clone()) {
                        bad.push(LoadError {
                            path,
                            error: format!("duplicate memory id {}", memory.meta.id),
                        });
                        continue;
                    }
                    ok.push(Loaded { memory, path })
                }
                Err(e) => bad.push(LoadError {
                    path,
                    error: format!("{e:#}"),
                }),
            }
        }
        Ok((ok, bad))
    }

    pub fn find_path(&self, id: &str) -> Result<Option<PathBuf>> {
        Ok(self.paths()?.into_iter().find(|p| {
            p.file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s == id || s.starts_with(&format!("{id}-")))
        }))
    }

    pub fn get(&self, id: &str) -> Result<Memory> {
        let path = self
            .find_path(id)?
            .ok_or_else(|| anyhow!("no memory with id {id}"))?;
        let text = fs::read_to_string(&path)?;
        Memory::parse_file(&text).with_context(|| format!("parsing {}", path.display()))
    }

    /// Write (or rewrite) a memory. Removes any older file for the same id,
    /// e.g. when the visibility changes.
    pub fn put(&self, memory: &Memory) -> Result<PathBuf> {
        let dir = self.dir_for(memory.meta.visibility);
        fs::create_dir_all(dir)?;
        let path = dir.join(memory.file_name());
        if let Some(old) = self.find_path(memory.id())?
            && old != path
        {
            fs::remove_file(old)?;
        }
        write_atomic(&path, memory.to_file_string()?.as_bytes())?;
        self.bump_generation()?;
        Ok(path)
    }

    /// Marker rewritten on every write so the index notices changes even on
    /// filesystems with coarse mtimes.
    pub fn generation_path(&self) -> PathBuf {
        self.private_dir
            .parent()
            .unwrap_or(&self.private_dir)
            .join("generation")
    }

    fn bump_generation(&self) -> Result<()> {
        write_atomic(&self.generation_path(), crate::model::new_id().as_bytes())
    }

    pub fn delete(&self, id: &str) -> Result<bool> {
        match self.find_path(id)? {
            Some(p) => {
                fs::remove_file(p)?;
                self.bump_generation()?;
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

/// Write via a temp file and rename, so readers never see a half-written file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or_else(|| anyhow!("path has no parent"))?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
        std::process::id()
    ));
    fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("renaming into {}", path.display()))?;
    Ok(())
}
