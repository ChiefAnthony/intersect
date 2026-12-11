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
        atomic_write(&path, doc.as_bytes())
    }

    pub fn load_capture(&self, id: &CaptureId) -> Result<CaptureItem, VaultError> {
        Self::parse_capture_file(&self.capture_path(id))
    }

    /// All captures, oldest first (ties broken by id).
    pub fn list_captures(&self) -> Result<Vec<CaptureItem>, VaultError> {
        let mut out = Vec::new();
        for path in list_md_files(&self.captures_dir())? {
            if let Ok(item) = Self::parse_capture_file(&path) {
                out.push(item);
            }
        }
        out.sort_by(|a, b| (a.captured_at, &a.id).cmp(&(b.captured_at, &b.id)));
        Ok(out)
    }
}
