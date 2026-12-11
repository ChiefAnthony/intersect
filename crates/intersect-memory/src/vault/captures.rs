use super::*;

impl VaultStore {
    pub fn parse_capture_file(path: &Path) -> Result<CaptureItem, VaultError> {
        let raw = fs::read_to_string(path).map_err(|e| VaultError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
        let (yaml, _) = split_frontmatter(&raw, path)?;
        serde_yaml_ng::from_str(yaml).map_err(|e| VaultError::Yaml {
            path: path.to_path_buf(),
            source: e,
        })
    }

    pub fn save_capture(&self, capture: &CaptureItem) -> Result<(), VaultError> {
        let path = self.capture_path(&capture.id);
        let mut body = format!("# {}\n", capture.concept);
        if let Some(src) = &capture.source {
            match src.line {
                Some(line) => body.push_str(&format!("\nSource: {}:{line}\n", src.path)),
                None => body.push_str(&format!("\nSource: {}\n", src.path)),
            }
        }
        let doc = render_frontmatter_doc(capture, &body, &path)?;
        atomic_write(&path, doc.as_bytes())?;
        if let Some(key) = path.file_name().map(OsString::from)
            && let Ok(mut cache) = self.dag_cache.write()
        {
            if let Some(stamp) = FileStamp::of_path(&path) {
                cache.captures.insert(key, (stamp, Some(capture.clone())));
            } else {
                cache.captures.remove(&key);
            }
        }
        Ok(())
    }

    pub fn load_capture(&self, id: &CaptureId) -> Result<CaptureItem, VaultError> {
        Self::parse_capture_file(&self.capture_path(id))
    }

    /// All captures, oldest first (ties broken by id).
    pub fn list_captures(&self) -> Result<Vec<CaptureItem>, VaultError> {
        let files = list_md_files_with_stamps(&self.captures_dir())?;
        let mut out = Vec::with_capacity(files.len());
        let mut updates: Vec<(OsString, FileStamp, Option<CaptureItem>)> = Vec::new();
        {
            let cache = self
                .dag_cache
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (path, stamp) in &files {
                let fname = path.file_name();
                let cached = stamp.and_then(|s| {
                    fname
                        .and_then(|n| cache.captures.get(n))
                        .filter(|(cs, _)| *cs == s)
                        .map(|(_, entry)| entry)
                });
                match cached {
                    Some(Some(item)) => out.push(item.clone()),
                    Some(None) => {}
                    None => match Self::parse_capture_file(path) {
                        Ok(item) => {
                            if let (Some(s), Some(n)) = (*stamp, fname) {
                                updates.push((n.to_os_string(), s, Some(item.clone())));
                            }
                            out.push(item);
                        }
                        Err(_) => {
                            if let (Some(s), Some(n)) = (*stamp, fname) {
                                updates.push((n.to_os_string(), s, None));
                            }
                        }
                    },
                }
            }
        }
        if !updates.is_empty() {
            let mut cache = self
                .dag_cache
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (name, stamp, entry) in updates {
                cache.captures.insert(name, (stamp, entry));
            }
            if cache.captures.len() > files.len() {
                let live: BTreeSet<&std::ffi::OsStr> =
                    files.iter().filter_map(|(p, _)| p.file_name()).collect();
                cache.captures.retain(|n, _| live.contains(n.as_os_str()));
            }
        }
        out.sort_by(|a, b| (a.captured_at, &a.id).cmp(&(b.captured_at, &b.id)));
        Ok(out)
    }
}
