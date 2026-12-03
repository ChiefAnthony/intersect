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
        let yaml = serde_yaml_ng::to_string(capture).map_err(|e| VaultError::Yaml {
            path: path.clone(),
            source: e,
        })?;
        let mut doc = format!("---\n{yaml}");
        if !yaml.ends_with('\n') {
            doc.push('\n');
        }
        doc.push_str(&format!("---\n# {}\n", capture.concept));
        if let Some(src) = &capture.source {
            match src.line {
                Some(line) => doc.push_str(&format!("\nSource: {}:{line}\n", src.path)),
                None => doc.push_str(&format!("\nSource: {}\n", src.path)),
            }
        }
        atomic_write(&path, doc.as_bytes())
    }

    pub fn load_capture(&self, id: &CaptureId) -> Result<CaptureItem, VaultError> {
        Self::parse_capture_file(&self.capture_path(id))
    }

    /// All captures, oldest first (ties broken by id).
    pub fn list_captures(&self) -> Result<Vec<CaptureItem>, VaultError> {
        let mut out = Vec::new();
        for entry in fs::read_dir(self.captures_dir()).map_err(|e| VaultError::Io {
            path: self.captures_dir(),
            source: e,
        })? {
            let path = entry
                .map_err(|e| VaultError::Io {
                    path: self.captures_dir(),
                    source: e,
                })?
                .path();
            if path.extension().and_then(|e| e.to_str()) == Some("md")
                && let Ok(item) = Self::parse_capture_file(&path)
            {
                out.push(item);
            }
        }
        out.sort_by(|a, b| (a.captured_at, &a.id).cmp(&(b.captured_at, &b.id)));
        Ok(out)
    }

}
